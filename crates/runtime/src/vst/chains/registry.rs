//! Chain ownership identity, slot seating, and per-document chain registry.

use super::*;

/// The lane of a chain owner.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(super) enum OwnerLane {
    /// The number of a lane of the lane table: see [`LaneTable`]. A note of
    /// a labeled statement carries the number as the tag `#n`. A note with
    /// no tag of a score with no label has the lane of the empty label.
    Lane(u64),
    /// The tag `#n` of a note of a text whose label rewrite wrote places:
    /// the place of the statement among the labeled statements. See
    /// [`ScoreLanes::places`].
    Place(u64),
    /// Each other tag: the run-time name of a lane with no statement.
    Name(String),
    /// A note with no tag of a score with labels, of a direct pattern or of
    /// a render: the orbit of the note.
    NoLane(u8),
}

impl OwnerLane {
    /// The lane of a note. `lanes` are the lanes of the text of the note,
    /// and `None` for a note of a render.
    pub(super) fn of(value: &serde_json::Value, lanes: Option<&ScoreLanes>) -> Self {
        let tag = value
            .get("__rustel_lane")
            .and_then(serde_json::Value::as_str);
        let Some(tag) = tag else {
            let mut lanes = lanes.into_iter().flat_map(ScoreLanes::lanes);
            return match lanes.find(|(_, label, ..)| label.is_empty()) {
                Some((number, ..)) => Self::Lane(number),
                None => Self::NoLane(orbit(value)),
            };
        };
        match tag.strip_prefix('#').and_then(|number| number.parse().ok()) {
            Some(place) if lanes.is_some_and(ScoreLanes::places) => Self::Place(place),
            Some(number) => Self::Lane(number),
            None => Self::Name(tag.to_owned()),
        }
    }

    /// True for a lane the score names at run time: a name, or a place.
    /// See [`ChainRegistry::grown`].
    pub(super) fn run_time(&self) -> bool {
        matches!(self, Self::Name(_) | Self::Place(_))
    }

    /// The number of a lane of the lane table.
    pub(super) fn number(&self) -> Option<u64> {
        match self {
            Self::Lane(number) => Some(*number),
            _ => None,
        }
    }
}

/// The orbit of a note, as the voice reads it: 1 with no `orbit`.
pub(super) fn orbit(value: &serde_json::Value) -> u8 {
    let orbit = value.get("orbit").and_then(serde_json::Value::as_f64);
    let last = (rustel_audio::MAX_ORBITS - 1) as f64;
    orbit.unwrap_or(1.0).clamp(0.0, last) as u8
}

/// A chain owns its copies independently of the values of its notes. Only a
/// note with no lane has its orbit in its owner: see [`OwnerLane::NoLane`].
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(super) struct ChainOwner {
    pub(super) lane: OwnerLane,
    pub(super) plugins: [Option<PluginOwner>; rustel_audio::EFFECT_CHAIN + 1],
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(super) struct PluginOwner {
    pub(super) binding: Option<String>,
    pub(super) name: String,
    pub(super) preset: Option<String>,
}

impl PluginOwner {
    pub(super) fn from_value(value: &serde_json::Value) -> Option<Self> {
        Some(Self {
            binding: value
                .get("__rustel_binding")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
            name: value.get("name")?.as_str()?.to_owned(),
            preset: preset_name(value),
        })
    }

    /// True for a call of the same plugin with the same preset: one copy
    /// serves the two calls.
    pub(super) fn same_plugin(&self, other: &Self) -> bool {
        self.same_name(other) && self.preset == other.preset
    }

    /// True for a call of the same plugin, with any preset.
    pub(super) fn same_name(&self, other: &Self) -> bool {
        canonical(&self.name) == canonical(&other.name)
    }
}

pub(super) fn preset_name(value: &serde_json::Value) -> Option<String> {
    match value.get("preset")? {
        serde_json::Value::String(name) => Some(name.clone()),
        serde_json::Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// The instrument call of a note. A Csound note has none: the instrument
/// of its score makes its sound, and the voice drops the call.
pub(super) fn instrument_call(value: &serde_json::Value) -> Option<&serde_json::Value> {
    let csound = value.get("csound").is_some() || value.get("csoundm").is_some();
    value.get("vsti").filter(|_| !csound)
}

/// The name of each plugin call of a note, with true for `.vsti()`.
pub(crate) fn called_plugins(value: &serde_json::Value) -> impl Iterator<Item = (&str, bool)> {
    let effects = value.get("vst").and_then(serde_json::Value::as_array);
    let effects = effects.into_iter().flatten().map(|plugin| (plugin, false));
    let instrument = instrument_call(value).map(|plugin| (plugin, true));
    effects
        .chain(instrument)
        .filter_map(|(plugin, instrument)| Some((plugin.get("name")?.as_str()?, instrument)))
}

impl ChainOwner {
    /// The owner of the chain of a note with a plugin. `lanes` are the lanes
    /// of the text of the note: see [`OwnerLane::of`].
    pub(super) fn from_value(
        value: &serde_json::Value,
        lanes: Option<&ScoreLanes>,
    ) -> Option<Self> {
        let mut plugins = std::array::from_fn(|_| None);
        if let Some(effects) = value.get("vst").and_then(serde_json::Value::as_array) {
            for (slot, plugin) in plugins
                .iter_mut()
                .take(rustel_audio::EFFECT_CHAIN)
                .zip(effects)
            {
                *slot = PluginOwner::from_value(plugin);
            }
        }
        plugins[rustel_audio::EFFECT_CHAIN] =
            instrument_call(value).and_then(PluginOwner::from_value);
        plugins.iter().any(Option::is_some).then(|| Self {
            lane: OwnerLane::of(value, lanes),
            plugins,
        })
    }

    /// True when `later` is this chain with zero or more effects at its
    /// end. Each copy of this chain then serves `later` on its stage: see
    /// [`seat`].
    pub(super) fn grows_to(&self, later: &Self) -> bool {
        let mut stages = self.plugins.iter().zip(&later.plugins).enumerate();
        stages.all(|(stage, pair)| match pair {
            (Some(mine), Some(theirs)) => mine.same_plugin(theirs),
            (None, None) => true,
            (None, Some(_)) => stage < rustel_audio::EFFECT_CHAIN,
            (Some(_), None) => false,
        })
    }

    /// How well this chain fits `later`, an owner of the same lane with a
    /// new text, or `None` with no plugin in common. More is better: the
    /// same instrument and preset, the same instrument, then the effects
    /// whose copies the chain keeps, in any order: see [`seat`].
    pub(super) fn fit(&self, later: &Self) -> Option<(bool, bool, usize)> {
        if self.lane != later.lane {
            return None;
        }
        let theirs = || later.plugins.iter().flatten();
        let shared = |mine: &PluginOwner| theirs().any(|theirs| mine.same_name(theirs));
        if !self.plugins.iter().flatten().any(shared) {
            return None;
        }
        let instrument = rustel_audio::EFFECT_CHAIN;
        let (same, named) = match (&self.plugins[instrument], &later.plugins[instrument]) {
            (Some(mine), Some(theirs)) => (mine.same_plugin(theirs), mine.same_name(theirs)),
            _ => (false, false),
        };
        // A copy serves one call of its plugin and preset.
        let mut copies: Vec<&PluginOwner> = self.plugins[..instrument].iter().flatten().collect();
        let effects = later.plugins[..instrument].iter().flatten();
        let kept = effects.filter(|theirs| {
            let copy = copies.iter().position(|mine| mine.same_plugin(theirs));
            copy.map(|copy| copies.swap_remove(copy)).is_some()
        });
        Some((same, named, kept.count()))
    }

    /// The plugin calls of the owner on the chain `chain`, each with the
    /// slot of its copy: see [`slot_of`].
    pub(super) fn copies(
        &self,
        chain: u64,
        stages: [u8; rustel_audio::EFFECT_CHAIN],
    ) -> impl Iterator<Item = (InsertSlot, &PluginOwner)> {
        let calls = self.plugins.iter().enumerate();
        calls.filter_map(move |(place, plugin)| {
            let plugin = plugin.as_ref()?;
            Some((slot_of(chain, stages, place), plugin))
        })
    }

    /// The first plugin call of the owner: see [`call_order`].
    pub(super) fn call(&self) -> (&str, u64) {
        let plugins = self.plugins.iter().flatten();
        let bindings = plugins.filter_map(|plugin| plugin.binding.as_deref());
        bindings.map(call_order).min().unwrap_or(("", u64::MAX))
    }
}

/// The order of a plugin call among the calls of a score. The binding of a
/// call is the path of its scope, `p` and the number of the call in the
/// scope.
pub(super) fn call_order(binding: &str) -> (&str, u64) {
    match binding.rsplit_once('p') {
        Some((scope, number)) => (scope, number.parse().unwrap_or(u64::MAX)),
        None => (binding, u64::MAX),
    }
}

/// A chain that left the score text has this much play before it ends: see
/// [`Chains::tick`]. In this time the new score takes each chain it still
/// has.
pub(super) const CHAIN_GRACE: Duration = Duration::from_secs(5);
/// A chain with a plugin the body of its lane does not name ends after this
/// much play with no note: a chain of a lane with no statement, of no lane,
/// or with a plugin from a variable or a helper. A surplus chain ends after
/// this time too: see [`ChainRegistry::surplus`]. See [`Chains::tick`].
pub(super) const CHAIN_UNSEEN_LIMIT: Duration = Duration::from_secs(600);

/// A chain of a registry. Each time is a time of the clock of the chains:
/// see [`Chains::tick`].
#[derive(Clone, PartialEq)]
pub(super) struct Chain {
    pub(super) id: u64,
    /// The stage of each effect call of the owner, in call order: see
    /// [`seat`].
    pub(super) stages: [u8; rustel_audio::EFFECT_CHAIN],
    /// The count of all uses at the last use of this chain: the order.
    pub(super) used: u64,
    /// The score change at the last use.
    pub(super) epoch: u64,
    /// The time of the last use.
    pub(super) seen: Duration,
    /// The document of the last use: see [`ChainRegistry::document`].
    pub(super) document: u64,
    /// The time the lane of the chain left the score in play: see
    /// [`ChainRegistry::score_changed`]. A closed chain has the time its
    /// document left play, whatever its lane: see [`ChainRegistry::leave`].
    pub(super) left: Option<Duration>,
    /// The time the body of the lane lost the plugin of each call of the
    /// owner, until the body names it again or a note uses the chain: see
    /// [`ChainRegistry::score_changed`].
    pub(super) lost: [Option<Duration>; rustel_audio::EFFECT_CHAIN + 1],
    /// The keys the chain lost: the copy of each stage where an owner took
    /// the chain with another plugin or preset, or with no call, with the
    /// time of the take. See [`ChainRegistry::take`]. The host keeps such a
    /// copy [`CHAIN_GRACE`] more: see [`Chains::wanted`].
    pub(super) dropped: Vec<(WantedCopy, Duration)>,
}

impl Chain {
    /// The start of the grace of the chain, or `None` for a chain with no
    /// grace. The chain ends [`CHAIN_GRACE`] later. Its lane left the score,
    /// or the body of its lane lost its instrument or the plugin of each
    /// call. `owner` is the owner of the chain.
    pub(super) fn grace(&self, owner: &ChainOwner) -> Option<Duration> {
        let calls = owner.plugins.iter().zip(self.lost);
        let mut marks = calls.filter_map(|(plugin, lost)| plugin.as_ref().map(|_| lost));
        // The last loss, when each call with a plugin lost it.
        let last = marks.try_fold(Duration::ZERO, |last, lost| Some(last.max(lost?)));
        let instrument = self.lost[rustel_audio::EFFECT_CHAIN];
        let starts = [self.left, instrument, last];
        starts.into_iter().flatten().min()
    }

    /// The chain goes to `document` in place of its end, with no grace: see
    /// [`ChainRegistry::holders`].
    pub(super) fn hand_back(&mut self, document: u64) {
        self.document = document;
        (self.left, self.lost) = (None, Default::default());
    }
}

/// A new chain number. One count serves each registry of the process, so
/// the host never has one number for two chains.
pub(super) fn new_chain() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(rustel_audio::MAX_ORBITS as u64);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The slot of the plugin call at `place` of an owner of the chain `chain`:
/// an effect on its stage of `stages`, or the instrument after the effects.
/// The call at `place` has a name.
pub(super) fn slot_of(
    chain: u64,
    stages: [u8; rustel_audio::EFFECT_CHAIN],
    place: usize,
) -> InsertSlot {
    match stages.get(place) {
        Some(stage) => rustel_audio::effect_slot(chain, usize::from(*stage)),
        None => rustel_audio::instrument_slot(chain),
    }
}

/// The stage of each effect call of `owner` on a chain, in call order, and
/// [`NO_STAGE`](rustel_audio::NO_STAGE) for a call with no name. `units` are
/// the effect calls of the last owner of the chain, each with its stage, in
/// call order: none for a new chain. `dropped` are the keys the chain lost
/// in the last [`CHAIN_GRACE`]: see [`Chain::dropped`]. The engine runs the
/// copy of such a key on its stage until the next note of the chain. A call
/// sits on the stage of a unit of its plugin or on no unit, and a unit holds
/// one call. These rules pick the seat, each rule on a tie of the rule
/// before:
///
/// ```text
///   1. the most calls on a unit with their plugin and preset: each such
///      stage keeps its copy
///   2. the most calls on a unit of their plugin: a new preset keeps the
///      stage
///   3. the fewest pairs of calls on units in the reverse order: the stages
///      keep their order, and only calls in a new order change it
///   4. the first units: the k-th call of a plugin takes the k-th unit
/// ```
///
/// A call on no unit takes the free stage of a dropped key with its plugin
/// and preset, so an undo keeps the copy. Else it takes the lowest free
/// stage that no unit and no dropped key holds. So the stage of an effect
/// that leaves keeps its place for the fade, also through a second edit
/// before the next note. With no such stage, the call takes the lowest free
/// stage that no unit holds: the engine empties it at the next note. With
/// none, the call takes the lowest free stage. A new chain has the stages 0,
/// 1, 2 and 3 in call order, and effects in a new order keep their stages.
/// The engine takes the order of the stages from the note.
pub(super) fn seat(
    units: &[(&PluginOwner, u8)],
    dropped: &[CopyName<'_>],
    owner: &ChainOwner,
) -> [u8; rustel_audio::EFFECT_CHAIN] {
    const CALLS: usize = rustel_audio::EFFECT_CHAIN;
    let calls = &owner.plugins[..CALLS];
    // Each number below base^CALLS is one choice. Its digit k in this base
    // is the place in `units` of the unit of call k, or `none`.
    let (none, base) = (units.len(), units.len() + 1);
    let choices = (0..base.pow(CALLS as u32)).map(|number| -> [usize; CALLS] {
        std::array::from_fn(|call| number / base.pow(call as u32) % base)
    });
    let fits = |choice: &[usize; CALLS]| {
        let mut picks = calls.iter().zip(choice).enumerate();
        picks.all(|(place, (call, unit))| {
            let named = |call: &PluginOwner| units[*unit].0.same_name(call);
            *unit == none || (!choice[..place].contains(unit) && call.as_ref().is_some_and(named))
        })
    };
    let rank = |choice: &[usize; CALLS]| {
        let seated = || calls.iter().zip(choice).filter(|(_, unit)| **unit < none);
        let copies = seated().filter(|(call, unit)| {
            let copy = |call: &PluginOwner| units[**unit].0.same_plugin(call);
            call.as_ref().is_some_and(copy)
        });
        // The pairs of seated calls on units in the reverse order.
        let reversed = (0..CALLS).flat_map(|place| {
            let later = choice[place + 1..].iter();
            later.filter(move |unit| **unit < choice[place] && choice[place] < none)
        });
        let (copies, seated, reversed) = (copies.count(), seated().count(), reversed.count());
        (copies, seated, Reverse(reversed), Reverse(*choice))
    };
    let best = choices.filter(fits).max_by_key(rank);
    let choice = best.expect("the choice of no unit");
    let mut stages = [rustel_audio::NO_STAGE; CALLS];
    let mut free = [true; CALLS];
    for (stage, unit) in stages.iter_mut().zip(choice) {
        if let Some((_, at)) = units.get(unit) {
            (*stage, free[usize::from(*at)]) = (*at, false);
        }
    }
    let unit = |stage: &usize| units.iter().any(|(_, at)| usize::from(*at) == *stage);
    let key = |stage: &usize| {
        dropped
            .iter()
            .any(|(slot, ..)| usize::from(slot.stage) == *stage)
    };
    for (call, stage) in calls.iter().zip(&mut stages) {
        if let Some(call) = call
            && *stage == rustel_audio::NO_STAGE
        {
            // A dropped key with the plugin and preset of the call.
            let copy = |at: &usize| {
                dropped.iter().any(|(slot, name, preset)| {
                    usize::from(slot.stage) == *at
                        && canonical(name) == canonical(&call.name)
                        && *preset == call.preset.as_deref()
                })
            };
            let open = (0..CALLS).filter(|at| free[*at]);
            let lowest = open
                .min_by_key(|at| (!copy(at), unit(at) || key(at), unit(at), *at))
                .expect("a stage for each call");
            (*stage, free[lowest]) = (lowest as u8, false);
        }
    }
    stages
}

/// A plugin copy by name, as the chains have it: the slot, the plugin and
/// the preset.
pub(super) type CopyName<'a> = (InsertSlot, &'a str, Option<&'a str>);

/// The copy of a plugin with a preset at a slot, by name, as the host keeps
/// it: see [`Host::keep`].
pub(super) fn wanted_copy((slot, name, preset): CopyName<'_>) -> WantedCopy {
    WantedCopy {
        slot,
        name: name.to_owned(),
        preset: preset.map(str::to_owned),
    }
}

/// The chains of a score, each with its number for the audio engine and
/// the host.
///
/// An edit of a score often gives a chain a new owner text and leaves the
/// chain as it was: a plugin call above moves the call number, a new preset
/// changes one copy, and a `.p("$")` call above moves the name of a lane
/// with no statement. A new copy of each plugin for such an edit costs
/// memory and load time, and the old copy plays on for a time. So the notes
/// of a batch take their chains in one assignment, and an owner with a new
/// text takes a chain that the score did not use since its last change: see
/// [`Self::assign`].
///
/// A chain of a lane that left the text ends after [`CHAIN_GRACE`] of play,
/// and so does a chain whose lane body lost its plugins: see
/// [`Self::settle`].
///
/// A chain belongs to the document of its last use: see [`LaneTable`]. A
/// chain of the document of the registry is a chain in play, and a chain of
/// a document at rest is a rest chain. A rest chain waits for the next play
/// of its document: it keeps its marks, takes no place of the room and has
/// no [`CHAIN_UNSEEN_LIMIT`]. Each other chain is a closed chain: it ends
/// after its time.
///
/// Each session has a registry for its score in play, and the plan of a
/// session is a registry too: see [`Chains`]. Each render to a file has a
/// registry of its own: see [`render_chains`].
#[derive(Clone, PartialEq)]
pub(super) struct ChainRegistry {
    pub(super) owners: HashMap<ChainOwner, Chain>,
    pub(super) accessed: u64,
    /// The count of score changes.
    pub(super) epoch: u64,
    /// The plugin name of each call in the body of each lane of the score,
    /// by lane number. A lane that left keeps the names of its last body
    /// while a chain has the lane: see [`Self::leave`].
    pub(super) bodies: HashMap<u64, Vec<String>>,
    /// The document of the score.
    pub(super) document: u64,
    /// Each document at rest, with its rest order and the time it went to
    /// rest: see [`LaneTable::rest_orders`].
    pub(super) rest: HashMap<u64, (u64, Duration)>,
    /// The chains a snapshot of a document at rest has a copy of, each with
    /// the document of that snapshot, the one that went to rest last when 2
    /// snapshots have the chain: see [`Chains::snapshots`]. Such a chain goes
    /// to that document in place of its end, as a rest chain with no grace.
    /// So a document that plays again finds the chain, also when another
    /// document took it.
    pub(super) holders: HashMap<u64, u64>,
}

/// What one assignment gives: see [`ChainRegistry::assign`].
pub(super) struct Assignment {
    /// The seat of each owner, in the order of the owners. `None` for an
    /// owner with no room.
    pub(super) seats: Vec<Option<Seat>>,
    /// The chains that left the registry to make room. The host ends such a
    /// chain when no registry of the session has it: see [`keep_now`].
    pub(super) ended: Vec<u64>,
    /// The lane of the newest chain, when the registry has more chains than
    /// room and no chain ends to make room. The list of the output leaves
    /// that chain out.
    pub(super) cut: Option<OwnerLane>,
}

impl ChainRegistry {
    pub(super) fn new() -> Self {
        Self {
            owners: HashMap::new(),
            accessed: 0,
            epoch: 0,
            bodies: HashMap::new(),
            document: 0,
            rest: HashMap::new(),
            holders: HashMap::new(),
        }
    }

    /// A new score plays: `lanes` are the lanes of its text. A chain of a
    /// lane that left the text ends [`CHAIN_GRACE`] from now, and a chain
    /// of a lane that came back stays. A chain whose lane body lost its
    /// instrument, or the plugin of each call, ends [`CHAIN_GRACE`] from
    /// now too: see [`Chain::grace`]. The chain stays when the body names
    /// the plugin again, or when a note uses the chain: such a note takes
    /// the plugin from a variable or a helper. The chains of the score
    /// before stay for the new score to take. A rest chain keeps its marks,
    /// and a closed chain leaves: see [`Self::leave`].
    pub(super) fn score_changed(&mut self, lanes: &ScoreLanes, now: Duration) {
        self.epoch += 1;
        self.leave(lanes, now);
    }

    /// The documents of a score change: `document` plays, and each document
    /// of `rest` is at rest, with its rest order. A document that was at
    /// rest in `before` keeps its time, and a document that goes to rest now
    /// has the time `now`.
    pub(super) fn set_documents(
        &mut self,
        document: u64,
        rest: impl IntoIterator<Item = (u64, u64)>,
        before: &HashMap<u64, (u64, Duration)>,
        now: Duration,
    ) {
        self.document = document;
        let since = |at_rest: u64| before.get(&at_rest).map_or(now, |(_, since)| *since);
        let rest = rest.into_iter();
        self.rest = rest
            .map(|(at_rest, order)| (at_rest, (order, since(at_rest))))
            .collect();
    }

    /// Sets the holders from the snapshot of each document at rest: see
    /// [`Self::holders`]. A snapshot of a document that is not at rest here
    /// holds no chain: a plan of that document has the chains of its
    /// snapshot in play.
    pub(super) fn hold(&mut self, snapshots: &HashMap<u64, Vec<WantedCopy>>) {
        let mut holders: HashMap<u64, (u64, u64)> = HashMap::new();
        for (document, copies) in snapshots {
            let Some((order, _)) = self.rest.get(document) else {
                continue;
            };
            for copy in copies {
                let held = holders
                    .entry(copy.slot.chain)
                    .or_insert((*order, *document));
                *held = (*held).max((*order, *document));
            }
        }
        let holders = holders.into_iter();
        self.holders = holders
            .map(|(chain, (_, document))| (chain, document))
            .collect();
    }

    /// The chains in play: the chains of the document of the registry.
    pub(super) fn in_play(&self) -> impl Iterator<Item = (&ChainOwner, &Chain)> {
        let owners = self.owners.iter();
        owners.filter(|(_, chain)| chain.document == self.document)
    }

    /// The copies the chains of `document` want now, for its snapshot: the
    /// copy of each call with no lost mark of each chain of the document
    /// with no grace, and no key a chain lost. See [`Chains::snapshots`].
    pub(super) fn snapshot(&self, document: u64) -> Vec<WantedCopy> {
        let chains = self
            .owners
            .iter()
            .filter(|(owner, chain)| chain.document == document && chain.grace(owner).is_none());
        let mut copies: Vec<CopyName<'_>> = Vec::new();
        for (owner, chain) in chains {
            let calls = owner.plugins.iter().zip(chain.lost).enumerate();
            for (place, (plugin, lost)) in calls {
                if let Some(plugin) = plugin
                    && lost.is_none()
                {
                    let slot = slot_of(chain.id, chain.stages, place);
                    copies.push((slot, plugin.name.as_str(), plugin.preset.as_deref()));
                }
            }
        }
        copies.sort_unstable();
        copies.into_iter().map(wanted_copy).collect()
    }

    /// `document` plays again after its rest: each chain of its snapshot
    /// `copies` belongs to it again, and counts its [`CHAIN_UNSEEN_LIMIT`]
    /// from `now`. A plan of the document does this too, so its chains stay
    /// when the tab closes before the commit: see [`Chains::close`]. Each
    /// copy of the snapshot that the owner of its chain does not sit on goes
    /// to the keys the chain lost, with the time `now`. So the next owner of
    /// the chain sits on that copy, and the host keeps it [`CHAIN_GRACE`]
    /// more: see [`seat`].
    pub(super) fn come_back(&mut self, document: u64, copies: &[WantedCopy], now: Duration) {
        for (owner, chain) in &mut self.owners {
            let id = chain.id;
            let held = copies.iter().filter(|copy| copy.slot.chain == id);
            let mut held = held.peekable();
            if held.peek().is_none() {
                continue;
            }
            (chain.document, chain.seen) = (document, now);
            let seated: Vec<(InsertSlot, &PluginOwner)> =
                owner.copies(chain.id, chain.stages).collect();
            for copy in held {
                let on = |(slot, plugin): &(InsertSlot, &PluginOwner)| {
                    *slot == copy.slot
                        && canonical(&plugin.name) == canonical(&copy.name)
                        && plugin.preset == copy.preset
                };
                if !seated.iter().any(on) {
                    chain.dropped.retain(|(key, _)| key != copy);
                    chain.dropped.push((copy.clone(), now));
                }
            }
        }
    }

    /// Marks each chain of a lane with no statement in `lanes` with the time
    /// the lane left, and clears the mark of each chain of a lane in
    /// `lanes`. Marks each call of a chain whose plugin the body of the
    /// lane named before and does not name now, and clears the mark of each
    /// call whose plugin the body names. A rest chain keeps its marks: its
    /// score does not play. Marks each closed chain, whatever its lane: its
    /// document left play, and its score does not come back.
    pub(super) fn leave(&mut self, lanes: &ScoreLanes, now: Duration) {
        let bodies: HashMap<u64, &[String]> = lanes
            .lanes()
            .map(|(number, .., plugins)| (number, plugins))
            .collect();
        for (owner, chain) in &mut self.owners {
            if self.rest.contains_key(&chain.document) {
                continue;
            }
            if chain.document != self.document {
                chain.left = chain.left.or(Some(now));
                continue;
            }
            let Some(number) = owner.lane.number() else {
                continue;
            };
            let Some(names) = bodies.get(&number) else {
                chain.left = chain.left.or(Some(now));
                continue;
            };
            chain.left = None;
            let before = self.bodies.get(&number);
            for (plugin, lost) in owner.plugins.iter().zip(&mut chain.lost) {
                let Some(plugin) = plugin else {
                    continue;
                };
                let name = canonical(&plugin.name);
                if names.contains(&name) {
                    *lost = None;
                } else if before.is_some_and(|before| before.contains(&name)) {
                    lost.get_or_insert(now);
                }
            }
        }
        // A lane that comes back compares its body with the body it left
        // with.
        let chained: HashSet<u64> = self
            .owners
            .keys()
            .filter_map(|owner| owner.lane.number())
            .collect();
        self.bodies.retain(|number, _| chained.contains(number));
        let bodies = bodies
            .into_iter()
            .map(|(number, names)| (number, names.to_vec()));
        self.bodies.extend(bodies);
    }

    /// Gives each owner of a batch of notes its chain, in one assignment.
    /// `owners` are the owners of the notes, each one time, in the order of
    /// their first note, with true when that note plays. `room` is the most
    /// chains the registry holds. An owner takes the chain of the first step
    /// that gives one:
    ///
    /// ```text
    ///   1. its own chain
    ///   2. for an owner of a run-time lane: an unused chain of a run-time
    ///      lane that grows to it, see Self::grown
    ///   3. an unused chain of its lane with a plugin in common, see
    ///      Self::pair
    ///   4. a new chain, while the registry has room
    /// ```
    ///
    /// An unused chain has no note since the last score change. An owner
    /// takes a chain of any document, and the chain then belongs to the
    /// document of the registry. An owner with its own chain keeps the
    /// stages of the chain, and an owner that takes the chain of another
    /// owner sits on its units: see [`seat`]. The room counts the chains in
    /// play. With no room, `spare` gives the chain in play that ends to make
    /// room: see [`Self::make_room`]. An owner gets no chain when `spare`
    /// gives none. With more chains in play than room and no chain that
    /// ends, the owner of each newest chain above the room gets no chain
    /// too: the list of the output leaves that chain out.
    pub(super) fn assign(
        &mut self,
        owners: &[(ChainOwner, bool)],
        room: usize,
        now: Duration,
        spare: fn(&Self) -> Option<ChainOwner>,
    ) -> Assignment {
        let touched = owners.iter().map(|(owner, _)| self.touch(owner, now));
        let mut seats: Vec<Option<Seat>> = touched.collect();
        for ((owner, sounds), seat) in owners.iter().zip(&mut seats) {
            if seat.is_none()
                && owner.lane.run_time()
                && let Some(old) = self.grown(owner, *sounds)
            {
                *seat = Some(self.take(&old, owner, now));
            }
        }
        self.pair(owners, &mut seats, now);
        let (mut ended, mut cut) = (Vec::new(), None);
        // A Csound chain that sounds now takes a place of the room.
        while self.in_play().count() > room {
            let Some(old) = spare(self) else {
                // The list of the output leaves out the newest chains above
                // the room. Their notes play with no plugin, so they ask the
                // output for no bus.
                let mut ids: Vec<u64> = self.in_play().map(|(_, chain)| chain.id).collect();
                ids.sort_unstable();
                let over = &ids[room..];
                for seat in &mut seats {
                    if seat.is_some_and(|seat| over.contains(&seat.chain)) {
                        *seat = None;
                    }
                }
                let newest = self.in_play().max_by_key(|(_, chain)| chain.id);
                cut = newest.map(|(owner, _)| owner.lane.clone());
                break;
            };
            ended.extend(self.make_room(&old));
        }
        for ((owner, _), seat) in owners.iter().zip(&mut seats) {
            if seat.is_some() {
                continue;
            }
            if self.in_play().count() >= room {
                let Some(old) = spare(self) else {
                    continue;
                };
                ended.extend(self.make_room(&old));
            }
            *seat = Some(self.insert(owner, now));
        }
        Assignment { seats, ended, cut }
    }

    /// Ends the chain of `old` to make room, and gives its number. A chain a
    /// snapshot holds goes to the document of the snapshot in place of its
    /// end, and leaves the room too: see [`Self::holders`].
    pub(super) fn make_room(&mut self, old: &ChainOwner) -> Option<u64> {
        let chain = self.owners.get_mut(old)?;
        if let Some(document) = self.holders.get(&chain.id) {
            chain.hand_back(*document);
            return None;
        }
        self.owners.remove(old).map(|gone| gone.id)
    }

    /// The seat of `owner` on its chain, in use now: its use, its score
    /// change and its time. A use ends the mark of each plugin the body of
    /// the lane lost: the owner has a plugin at each stage of the chain.
    /// The chain belongs to the document of the registry now. A use by the
    /// score of another document ends the mark of a lane that left too: the
    /// lane of the note is in the text in play. `None` when the registry
    /// has no chain of the owner.
    pub(super) fn touch(&mut self, owner: &ChainOwner, now: Duration) -> Option<Seat> {
        let chain = self.owners.get_mut(owner)?;
        self.accessed += 1;
        (chain.used, chain.epoch) = (self.accessed, self.epoch);
        (chain.seen, chain.lost) = (now, Default::default());
        if chain.document != self.document {
            (chain.document, chain.left) = (self.document, None);
        }
        Some(Seat {
            chain: chain.id,
            stages: chain.stages,
        })
    }

    /// Gives `owner` the chain of `old`, in use now. Each effect of `owner`
    /// sits on a stage of the chain: see [`seat`]. The copy of each stage
    /// and of the instrument where `owner` has another plugin or preset, or
    /// no call, goes to the keys the chain lost: see [`Chain::dropped`].
    pub(super) fn take(&mut self, old: &ChainOwner, owner: &ChainOwner, now: Duration) -> Seat {
        let mut chain = self.owners.remove(old).expect("a chain of the registry");
        let effects = old.plugins.iter().zip(chain.stages);
        let units: Vec<(&PluginOwner, u8)> = effects
            .filter_map(|(plugin, stage)| Some((plugin.as_ref()?, stage)))
            .collect();
        let young = chain
            .dropped
            .iter()
            .filter(|(_, at)| now.saturating_sub(*at) < CHAIN_GRACE);
        let dropped: Vec<CopyName<'_>> = young
            .map(|(copy, _)| (copy.slot, copy.name.as_str(), copy.preset.as_deref()))
            .collect();
        let stages = seat(&units, &dropped, owner);
        let kept: Vec<(InsertSlot, &PluginOwner)> = owner.copies(chain.id, stages).collect();
        for (slot, mine) in old.copies(chain.id, chain.stages) {
            if !kept
                .iter()
                .any(|(at, theirs)| *at == slot && mine.same_plugin(theirs))
            {
                let copy = wanted_copy((slot, mine.name.as_str(), mine.preset.as_deref()));
                chain.dropped.push((copy, now));
            }
        }
        chain.stages = stages;
        self.owners.insert(owner.clone(), chain);
        self.touch(owner, now).expect("the chain of the owner")
    }

    /// Gives `owner` a new chain, in use now. Its effects sit on the stages
    /// 0, 1, 2 and 3 in call order: see [`seat`].
    pub(super) fn insert(&mut self, owner: &ChainOwner, now: Duration) -> Seat {
        let chain = Chain {
            id: new_chain(),
            stages: seat(&[], &[], owner),
            used: 0,
            epoch: self.epoch,
            seen: now,
            document: self.document,
            left: None,
            lost: Default::default(),
            dropped: Vec::new(),
        };
        self.owners.insert(owner.clone(), chain);
        self.touch(owner, now).expect("the new chain")
    }

    /// The owner of the unused chain of a run-time lane that grows to
    /// `owner`, an owner of a run-time lane: see [`ChainOwner::grows_to`].
    /// A lane above moves the run-time name of a lane, and a call above
    /// moves each call number after it, so such a chain is often the same
    /// chain with a new owner. The chain with the fewest plugins to add goes
    /// first, then a chain of the lane of the owner, then the lowest number.
    /// A note of a lane that does not play, with `sounds` false, takes only
    /// a chain of its own lane.
    pub(super) fn grown(&self, owner: &ChainOwner, sounds: bool) -> Option<ChainOwner> {
        let plugins = |owner: &ChainOwner| owner.plugins.iter().flatten().count();
        let unused = self.owners.iter().filter(|(old, chain)| {
            let lane = old.lane.run_time() && (sounds || old.lane == owner.lane);
            chain.epoch < self.epoch && lane && old.grows_to(owner)
        });
        let order = |(old, chain): &(&ChainOwner, &Chain)| {
            (
                plugins(owner) - plugins(old),
                old.lane != owner.lane,
                chain.id,
            )
        };
        unused.min_by_key(order).map(|(old, _)| old.clone())
    }

    /// Gives each owner with no chain yet an unused chain of its lane with a
    /// plugin in common: see [`ChainOwner::fit`]. The best pair goes first,
    /// and each owner and each chain pairs one time. Pairs that fit as well
    /// go in call order: the k-th owner takes the k-th chain. An owner with
    /// fewer effects takes the chain too: see [`Self::take`].
    pub(super) fn pair(
        &mut self,
        owners: &[(ChainOwner, bool)],
        seats: &mut [Option<Seat>],
        now: Duration,
    ) {
        let unused = self
            .owners
            .iter()
            .filter(|(_, chain)| chain.epoch < self.epoch);
        let unused: Vec<(ChainOwner, u64)> =
            unused.map(|(old, chain)| (old.clone(), chain.id)).collect();
        let mut pairs = Vec::new();
        for (at, (owner, _)) in owners.iter().enumerate() {
            if seats[at].is_some() {
                continue;
            }
            for (place, (old, id)) in unused.iter().enumerate() {
                if let Some((same, named, effects)) = old.fit(owner) {
                    let fit = (Reverse(same), Reverse(named), Reverse(effects));
                    pairs.push(((fit, owner.call(), old.call(), *id), at, place));
                }
            }
        }
        pairs.sort_by_key(|(order, ..)| *order);
        let (mut asked, mut paired) = (vec![false; owners.len()], vec![false; unused.len()]);
        for (_, at, place) in pairs {
            if asked[at] || paired[place] {
                continue;
            }
            (asked[at], paired[place]) = (true, true);
            seats[at] = Some(self.take(&unused[place].0, &owners[at].0, now));
        }
    }

    /// The owner of the unused chain in play in grace with the oldest time,
    /// then the lowest number: see [`Chain::grace`]. With no such chain, the
    /// owner of the unused surplus chain in play with the oldest note: see
    /// [`Self::surplus`].
    pub(super) fn in_grace(&self) -> Option<ChainOwner> {
        let unused = self.in_play().filter(|(_, chain)| chain.epoch < self.epoch);
        let grace = unused.filter_map(|(owner, chain)| {
            let start = chain.grace(owner);
            let time = start.or_else(|| self.surplus(owner).then_some(chain.seen))?;
            Some(((start.is_none(), time, chain.id), owner))
        });
        grace
            .min_by_key(|(order, _)| *order)
            .map(|(_, owner)| owner.clone())
    }

    /// The owner of the unused chain in play with the oldest use: see
    /// [`render_chains`].
    pub(super) fn oldest_unused(&self) -> Option<ChainOwner> {
        let unused = self.in_play().filter(|(_, chain)| chain.epoch < self.epoch);
        unused
            .min_by_key(|(_, chain)| chain.used)
            .map(|(owner, _)| owner.clone())
    }

    /// Takes out the chains that left the score, after their time: see
    /// [`Self::due`]. Gives their numbers. A chain a snapshot holds goes to
    /// the document of the snapshot: see [`Self::end`].
    pub(super) fn settle(&mut self, now: Duration) -> Vec<u64> {
        let gone = self.due(now);
        self.take_out(gone, now)
    }

    /// The chains whose time passed at `now`. A chain ends [`CHAIN_GRACE`]
    /// after the start of its grace: see [`Chain::grace`]. A chain with a
    /// plugin the body of its lane does not name, and a surplus chain, end
    /// [`CHAIN_UNSEEN_LIMIT`] after the last note, when no note used the
    /// chain since the last score change: see [`Self::unnamed`] and
    /// [`Self::surplus`]. A rest chain waits for the play of its document
    /// with no such limit.
    pub(super) fn due(&self, now: Duration) -> Vec<u64> {
        let past = |at: Option<Duration>, time: Duration| {
            at.is_some_and(|at| now.saturating_sub(at) >= time)
        };
        let due = self.owners.iter().filter(|(owner, chain)| {
            let unseen = chain.epoch < self.epoch
                && !self.rest.contains_key(&chain.document)
                && past(Some(chain.seen), CHAIN_UNSEEN_LIMIT)
                && (self.unnamed(owner, chain) || self.surplus(owner));
            unseen || past(chain.grace(owner), CHAIN_GRACE)
        });
        due.map(|(_, chain)| chain.id).collect()
    }

    /// True when the chain has a plugin the body of its lane does not name:
    /// each plugin of a chain of a run-time lane or of no lane, and a plugin
    /// a lane takes from a variable or a helper. A plugin the body lost
    /// counts in [`Chain::grace`] instead, until a note uses the chain.
    pub(super) fn unnamed(&self, owner: &ChainOwner, chain: &Chain) -> bool {
        let Some(number) = owner.lane.number() else {
            return true;
        };
        let names = self.bodies.get(&number).map_or(&[][..], Vec::as_slice);
        let calls = owner.plugins.iter().zip(&chain.lost);
        let mut kept =
            calls.filter_map(|(plugin, lost)| plugin.as_ref().filter(|_| lost.is_none()));
        kept.any(|plugin| !names.contains(&canonical(&plugin.name)))
    }

    /// True when more chains of the lane of `owner` hold one of its plugins
    /// than the body of the lane has calls of it: an edit took out an arm
    /// of a stack, an effect of `every` or a preset of an alternation, and
    /// the body still names the plugin. Such a chain that no note used
    /// since the last score change ends [`CHAIN_UNSEEN_LIMIT`] after its
    /// last note, and an output with no room takes it after the chains in
    /// grace: see [`Self::due`] and [`Self::in_grace`]. A chain a note used
    /// since the change stays, so a lane that alternates presets keeps its
    /// chains. Only the chains in play count: a lane of 2 documents has the
    /// rest chains of the other document too, for the body of that document.
    pub(super) fn surplus(&self, owner: &ChainOwner) -> bool {
        let Some(number) = owner.lane.number() else {
            return false;
        };
        let names = self.bodies.get(&number).map_or(&[][..], Vec::as_slice);
        let in_play = || self.in_play().map(|(other, _)| other);
        let lane = || in_play().filter(|other| other.lane == owner.lane);
        owner.plugins.iter().flatten().any(|plugin| {
            let name = canonical(&plugin.name);
            let calls = names.iter().filter(|called| **called == name).count();
            let holds = |other: &&ChainOwner| {
                let mut plugins = other.plugins.iter().flatten();
                plugins.any(|theirs| canonical(&theirs.name) == name)
            };
            calls > 0 && lane().filter(holds).count() > calls
        })
    }

    /// Takes out the chains with a number in `gone`, and each key a chain
    /// lost [`CHAIN_GRACE`] before `now` or earlier: see [`Chain::dropped`].
    /// A chain a snapshot holds goes to the document of the snapshot in
    /// place of its end: see [`Self::holders`].
    pub(super) fn end(&mut self, gone: &[u64], now: Duration) {
        let holders = &self.holders;
        self.owners.retain(|_, chain| {
            let ends = gone.contains(&chain.id);
            let held = holders.get(&chain.id).filter(|_| ends);
            if let Some(document) = held {
                chain.hand_back(*document);
            }
            held.is_some() || !ends
        });
        for chain in self.owners.values_mut() {
            chain
                .dropped
                .retain(|(_, at)| now.saturating_sub(*at) < CHAIN_GRACE);
        }
    }

    /// Takes out the chains with a number in `gone`: see [`Self::end`].
    /// Gives the chains that ended.
    pub(super) fn take_out(&mut self, mut gone: Vec<u64>, now: Duration) -> Vec<u64> {
        self.end(&gone, now);
        gone.retain(|chain| !self.holders.contains_key(chain));
        gone
    }

    /// Each chain of `document`, a document at rest that closed or gives its
    /// copies back, ends: see [`Chains::give_back`]. A chain a snapshot
    /// holds goes to the document of the snapshot. A chain of a lane of
    /// `lanes`, the lanes of the score of the registry, goes to the document
    /// of the registry when no chain in play has the lane: the score shares
    /// the lane, and no note of it took a chain yet. Such a chain counts its
    /// [`CHAIN_UNSEEN_LIMIT`] from `now`, as a chain whose document comes
    /// back from rest. Of the chains of one lane, a chain with a plugin the
    /// body of the lane names goes first, then the lowest number. A note of
    /// the lane takes only a chain with a plugin in common: see
    /// [`ChainOwner::fit`]. Gives the chains that ended.
    pub(super) fn close(&mut self, document: u64, lanes: &ScoreLanes, now: Duration) -> Vec<u64> {
        let shared: HashMap<u64, &[String]> = lanes
            .lanes()
            .map(|(number, .., plugins)| (number, plugins))
            .collect();
        let in_play = self.in_play().filter_map(|(owner, _)| owner.lane.number());
        let mut chained: HashSet<u64> = in_play.collect();
        let mut closing: Vec<(&ChainOwner, &mut Chain)> = self
            .owners
            .iter_mut()
            .filter(|(_, chain)| chain.document == document)
            .collect();
        let named = |owner: &ChainOwner| {
            let names = owner.lane.number().and_then(|lane| shared.get(&lane));
            let mut plugins = owner.plugins.iter().flatten();
            names
                .is_some_and(|names| plugins.any(|plugin| names.contains(&canonical(&plugin.name))))
        };
        closing.sort_unstable_by_key(|(owner, chain)| (!named(owner), chain.id));
        let mut ended = Vec::new();
        for (owner, chain) in closing {
            if let Some(holder) = self.holders.get(&chain.id) {
                chain.hand_back(*holder);
                continue;
            }
            let lane = owner.lane.number().filter(|lane| shared.contains_key(lane));
            if lane.is_some_and(|lane| chained.insert(lane)) {
                chain.hand_back(self.document);
                chain.seen = now;
                continue;
            }
            ended.push(chain.id);
        }
        self.owners.retain(|_, chain| !ended.contains(&chain.id));
        ended
    }

    /// Each chain of a closed document ends: `closed` gives true for such a
    /// document. A chain a snapshot holds goes to the document of the
    /// snapshot. Gives the chains that ended. See [`Self::end`].
    pub(super) fn end_closed(&mut self, closed: impl Fn(u64) -> bool, now: Duration) -> Vec<u64> {
        let chains = self.owners.values();
        let gone = chains.filter(|chain| closed(chain.document));
        let gone = gone.map(|chain| chain.id).collect();
        self.take_out(gone, now)
    }

    /// The chains of the output, the last used first: the chains in play,
    /// then the rest chains of each document that went to rest less than
    /// [`CHAIN_GRACE`] before `now`, `room` chains in all at most. So a
    /// document that plays again in that time finds its copies on their bus,
    /// and a rest chain takes no place of a chain in play. The list leaves
    /// out the newest chains in play above the room, as [`Self::assign`]
    /// does: their notes play with no plugin, so the output gives their bus
    /// to a chain that needs one after a short silence.
    pub(super) fn named(&self, room: usize, now: Duration) -> Vec<u64> {
        let by_use = |chains: &mut Vec<&Chain>| chains.sort_by_key(|chain| Reverse(chain.used));
        let mut chains: Vec<&Chain> = self.in_play().map(|(_, chain)| chain).collect();
        chains.sort_unstable_by_key(|chain| chain.id);
        chains.truncate(room.min(rustel_audio::MAX_INSERT_BUSES));
        by_use(&mut chains);
        let young = |chain: &&Chain| {
            let rest = self.rest.get(&chain.document);
            rest.is_some_and(|(_, since)| now.saturating_sub(*since) < CHAIN_GRACE)
        };
        let mut resting: Vec<&Chain> = self.owners.values().filter(young).collect();
        by_use(&mut resting);
        let room = room.saturating_sub(chains.len());
        chains.extend(resting.into_iter().take(room));
        chains.iter().map(|chain| chain.id).collect()
    }

    /// True when a chain here has the number `id`.
    pub(super) fn has(&self, id: u64) -> bool {
        self.owners.values().any(|chain| chain.id == id)
    }

    /// Brings a plan up to date with `playing`, the registry of the score
    /// in play. The plan gets each chain that score made after the plan, as
    /// a chain the planned score did not use. A chain of the plan with the
    /// same owner gives way: an engine holds the copies of the chain in
    /// play. Gives each chain that gave way and that only the plan had.
    pub(super) fn catch_up(&mut self, playing: &Self) -> Vec<u64> {
        let known: HashSet<u64> = self.owners.values().map(|chain| chain.id).collect();
        let before = self.epoch.saturating_sub(1);
        let mut ended = Vec::new();
        for (owner, chain) in &playing.owners {
            if known.contains(&chain.id) {
                continue;
            }
            let chain = Chain {
                epoch: chain.epoch.min(before),
                ..chain.clone()
            };
            let gave_way = self.owners.insert(owner.clone(), chain);
            let only_here = gave_way.filter(|chain| !playing.has(chain.id));
            ended.extend(only_here.map(|chain| chain.id));
        }
        self.accessed = self.accessed.max(playing.accessed);
        ended
    }
}
