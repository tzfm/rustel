//! SuperCollider server node tree (`Group`, `Synth`), audio/control
//! `Bus` allocation, `Buffer` descriptors, and `sclang` collection helpers.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::f64::consts::TAU;

use crate::dsp::{MAX_AUDIO_BUSES, MAX_CONTROL_BUSES, PersistentNodeSpec, ScBuffer};
use crate::pattern::{MaterializedEvent, PatRng};
pub use crate::tuning::{ScScale, ScTuning};
use crate::ugen::{SynthDef, SynthGraph};

/// Node insertion action matching SuperCollider's `addAction` symbols.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddAction {
    AddToHead,
    AddToTail,
    AddBefore,
    AddAfter,
    Replace,
}

impl AddAction {
    pub fn from_symbol(name: &str) -> Self {
        match name {
            "addToHead" => Self::AddToHead,
            "addToTail" => Self::AddToTail,
            "addBefore" => Self::AddBefore,
            "addAfter" => Self::AddAfter,
            "addReplace" | "replace" => Self::Replace,
            _ => Self::AddToHead,
        }
    }
}

/// Allocated audio or control bus (`Bus.audio(s, 2)`, `Bus.control(s, 1)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BusHandle {
    pub index: usize,
    pub channels: usize,
    pub is_control: bool,
}

/// Server group node (`Group.new`, `Group.head`, `Group.tail`, `Group.after`).
#[derive(Clone, Debug)]
pub struct GroupHandle {
    pub id: usize,
    pub order: i32,
}

/// Lifecycle state of an imperative server synth node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeState {
    Running,
    Released,
    Freed,
}

/// What a synth node plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SynthSource {
    /// `Synth(\name)`, a `SynthDef`.
    Def,
    /// `{ ... }.play`. A function without an `Out` ends on a release, because SuperCollider
    /// puts an envelope with a gate around it.
    Function { has_out: bool },
}

/// Live server synth node (`Synth(\name, [...], target, \addToTail)`).
#[derive(Clone, Debug)]
pub struct SynthNodeHandle {
    pub id: usize,
    pub synth_name: String,
    pub source: SynthSource,
    pub graph: SynthGraph,
    pub params: Vec<(String, f64)>,
    pub order: i32,
    pub state: NodeState,
}

/// Buffer allocation/load request produced at compile time and fulfilled off the
/// audio thread when staging a `ScProgramSpec`.
#[derive(Clone, Debug, PartialEq)]
pub enum BufferRequest {
    /// Load a sample by path or Rustel sample-library name (`Buffer.read(s, "...")`).
    Read {
        bufnum: usize,
        path: String,
        start_frame: usize,
        num_frames: Option<usize>,
    },
    /// Allocate a zero-filled buffer (`Buffer.alloc(s, frames, channels)` or `LocalBuf`).
    Alloc {
        bufnum: usize,
        frames: usize,
        channels: usize,
    },
    /// Load an explicit float collection (`Buffer.loadCollection(s, [...])`).
    Collection {
        bufnum: usize,
        channels: usize,
        samples: Vec<f32>,
    },
    /// Synthesize a classic sine/harmonic wavetable (`Buffer.sine1` / `sine2` / `sine3`).
    /// The three lists have one entry for each partial. A phase is in radians.
    SineTable {
        bufnum: usize,
        frames: usize,
        freqs: Vec<f64>,
        amps: Vec<f64>,
        phases: Vec<f64>,
    },
    /// Synthesize a Chebyshev polynomial waveshaper transfer table (`Buffer.cheby`).
    ChebyTable {
        bufnum: usize,
        frames: usize,
        amps: Vec<f64>,
    },
}

impl BufferRequest {
    pub fn bufnum(&self) -> usize {
        match self {
            Self::Read { bufnum, .. }
            | Self::Alloc { bufnum, .. }
            | Self::Collection { bufnum, .. }
            | Self::SineTable { bufnum, .. }
            | Self::ChebyTable { bufnum, .. } => *bufnum,
        }
    }

    /// Build a standalone default `ScBuffer` without external I/O (used directly
    /// for `Alloc`, `Collection`, `SineTable`, and as fallback for unresolved `Read`).
    pub fn materialize_local(&self, sample_rate: f64) -> ScBuffer {
        let sr = if sample_rate.is_finite() {
            sample_rate.clamp(1.0, 384_000.0)
        } else {
            48_000.0
        };
        match self {
            Self::Alloc {
                frames, channels, ..
            } => {
                let f = (*frames).min(48_000 * 10);
                let ch = (*channels).clamp(1, 2);
                ScBuffer::from_interleaved(sr, ch, vec![0.0; f * ch])
            }
            Self::Collection {
                channels, samples, ..
            } => ScBuffer::from_interleaved(sr, (*channels).clamp(1, 2), samples.clone()),
            Self::SineTable {
                frames,
                freqs,
                amps,
                phases,
                ..
            } => {
                let len = (*frames).clamp(64, 16_384);
                let mut data = vec![0.0f32; len];
                let mut peak = 0.0f64;
                for (i, out) in data.iter_mut().enumerate() {
                    let phase = TAU * (i as f64) / (len as f64);
                    let mut v = 0.0;
                    for ((&f, &a), &p) in freqs
                        .iter()
                        .zip(amps)
                        .zip(phases)
                        .take(MAX_WAVETABLE_HARMONICS)
                    {
                        v += a * libm::sin(phase * f + p);
                    }
                    if !v.is_finite() {
                        v = 0.0;
                    }
                    peak = peak.max(v.abs());
                    *out = v as f32;
                }
                if peak > 1e-6 && peak.is_finite() {
                    let norm = (1.0 / peak) as f32;
                    for s in &mut data {
                        *s *= norm;
                    }
                }
                ScBuffer::from_mono(sr, data)
            }
            Self::ChebyTable { frames, amps, .. } => {
                let len = (*frames).clamp(64, 16_384);
                let mut data = vec![0.0f32; len];
                let mut peak = 0.0f64;
                for (i, out) in data.iter_mut().enumerate() {
                    let x = -1.0 + 2.0 * (i as f64) / ((len - 1).max(1) as f64);
                    let mut v = 0.0;
                    // Evaluate Chebyshev polynomials T_1(x), T_2(x), ... via recurrence.
                    let mut t_prev = 1.0;
                    let mut t_curr = x;
                    for (h, &a) in amps.iter().take(MAX_WAVETABLE_HARMONICS).enumerate() {
                        let t_k = if h == 0 {
                            t_curr
                        } else {
                            let next = 2.0 * x * t_curr - t_prev;
                            t_prev = t_curr;
                            t_curr = next;
                            next
                        };
                        if a.is_finite() {
                            v += a * t_k;
                        }
                    }
                    if !v.is_finite() {
                        v = 0.0;
                    }
                    peak = peak.max(v.abs());
                    *out = v as f32;
                }
                if peak > 1e-6 && peak.is_finite() {
                    let norm = (1.0 / peak) as f32;
                    for s in &mut data {
                        *s *= norm;
                    }
                }
                ScBuffer::from_mono(sr, data)
            }
            Self::Read { .. } => {
                // Default synthetic percussion impulse fallback if host does not
                // resolve an external sample (runtime replaces this via SampleLibrary).
                let len = ((sr * 0.25) as usize).min(48_000 * 10);
                let mut data = Vec::with_capacity(len);
                for i in 0..len {
                    let t = i as f64 / sr;
                    let env = libm::exp(-t * 18.0);
                    let s = libm::sin(TAU * (120.0 + 280.0 * libm::exp(-t * 40.0)) * t) * env;
                    data.push(s as f32);
                }
                ScBuffer::from_mono(sr, data)
            }
        }
    }
}

/// Hard cap on allocated buffers per `.scd` program to prevent memory exhaustion.
pub const MAX_BUFFERS: usize = 32;
/// Hard cap on harmonic partials in `Buffer.sine1` / `Buffer.cheby` tables.
pub const MAX_WAVETABLE_HARMONICS: usize = 256;
/// Hard cap on cumulative local buffer samples allocated per `.scd` program.
const MAX_TOTAL_BUFFER_SAMPLES: usize = 2_000_000;
/// Hard cap on persistent server nodes per `.scd` program.
pub const MAX_PERSISTENT_NODES: usize = 128;
/// Hard cap on server groups tracked per `.scd` program.
const MAX_GROUPS: usize = 128;
/// Hard cap on stored parameters per persistent synth node.
const MAX_NODE_PARAMS: usize = 128;
/// Hard cap on scheduled top-level MIDI/OSC/clock events.
pub(crate) const MAX_SCHEDULED_EVENTS: usize = 1_024;

/// Node in the ordered server execution tree (either a `Group` with children or a leaf `Synth`).
#[derive(Clone, Debug)]
struct GroupChildren {
    children: Vec<usize>,
}

/// The server side of an `Ndef` that has a source.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Proxy {
    /// Its node in the tree.
    pub(crate) node: usize,
    /// Number of channels of its source.
    pub(crate) channels: usize,
}

/// Server execution state tracked during compilation of a `.scd` document.
#[derive(Clone, Debug)]
pub struct ServerState {
    next_audio_bus: usize,
    next_control_bus: usize,
    next_bufnum: usize,
    next_node_id: usize,
    pub groups: HashMap<usize, GroupHandle>,
    group_children: HashMap<usize, GroupChildren>,
    parent_of: HashMap<usize, usize>,
    pub synths: HashMap<usize, SynthNodeHandle>,
    /// Each proxy that has a source, by name.
    pub(crate) proxies: HashMap<String, Proxy>,
    /// What `aBus.set(...)` gave the control buses, by index.
    pub(crate) control_values: BTreeMap<usize, f64>,
    pub buffer_requests: Vec<BufferRequest>,
    pub scheduled_events: Vec<MaterializedEvent>,
    pub tempo_bps: Option<f64>,
}

impl Default for ServerState {
    fn default() -> Self {
        let mut groups = HashMap::new();
        let mut group_children = HashMap::new();
        // Default root group 1.
        groups.insert(1, GroupHandle { id: 1, order: 0 });
        group_children.insert(
            1,
            GroupChildren {
                children: Vec::new(),
            },
        );
        Self {
            // Bus 0 is main stereo hardware output; private audio buses start at 2.
            next_audio_bus: 2,
            next_control_bus: 0,
            next_bufnum: 0,
            next_node_id: 1000,
            groups,
            group_children,
            parent_of: HashMap::new(),
            synths: HashMap::new(),
            proxies: HashMap::new(),
            control_values: BTreeMap::new(),
            buffer_requests: Vec::new(),
            scheduled_events: Vec::new(),
            tempo_bps: None,
        }
    }
}

impl ServerState {
    pub fn alloc_audio_bus(&mut self, channels: usize) -> BusHandle {
        let ch = channels.clamp(1, 2);
        let idx = self.next_audio_bus.min(MAX_AUDIO_BUSES - 1);
        self.next_audio_bus = (self.next_audio_bus + 1).min(MAX_AUDIO_BUSES - 1);
        BusHandle {
            index: idx,
            channels: ch,
            is_control: false,
        }
    }

    pub fn alloc_control_bus(&mut self, channels: usize) -> BusHandle {
        let ch = channels.clamp(1, 8);
        let idx = self.next_control_bus.min(MAX_CONTROL_BUSES - 1);
        self.next_control_bus = (self.next_control_bus + ch).min(MAX_CONTROL_BUSES - 1);
        BusHandle {
            index: idx,
            channels: ch,
            is_control: true,
        }
    }

    /// `aBus.set(...)`. A control bus holds the value until a synth writes to it.
    pub(crate) fn set_bus(&mut self, bus: BusHandle, values: impl IntoIterator<Item = f64>) {
        if bus.is_control {
            let channels = bus.index..bus.index + bus.channels;
            let values = channels.zip(values).filter(|(_, value)| value.is_finite());
            self.control_values.extend(values);
        }
    }

    fn buffer_request_samples(req: &BufferRequest) -> usize {
        match req {
            BufferRequest::Alloc {
                frames, channels, ..
            } => frames.saturating_mul(*channels),
            BufferRequest::Collection { samples, .. } => samples.len(),
            BufferRequest::SineTable { frames, .. } | BufferRequest::ChebyTable { frames, .. } => {
                *frames
            }
            BufferRequest::Read { num_frames, .. } => num_frames.unwrap_or(4096),
        }
    }

    fn clamp_partials(list: &mut Vec<f64>) {
        list.truncate(MAX_WAVETABLE_HARMONICS);
        for v in list {
            if !v.is_finite() {
                *v = 0.0;
            }
        }
    }

    fn clamp_buffer_request(req: &mut BufferRequest, budget: usize) {
        match req {
            BufferRequest::Alloc {
                frames, channels, ..
            } => {
                let ch = (*channels).clamp(1, 2);
                *channels = ch;
                let max_frames = (budget / ch).max(16);
                *frames = (*frames).min(max_frames);
            }
            BufferRequest::SineTable {
                frames,
                freqs,
                amps,
                phases,
                ..
            } => {
                *frames = (*frames).min(budget.max(64));
                for list in [freqs, amps, phases] {
                    Self::clamp_partials(list);
                }
            }
            BufferRequest::ChebyTable { frames, amps, .. } => {
                *frames = (*frames).min(budget.max(64));
                Self::clamp_partials(amps);
            }
            BufferRequest::Collection { samples, .. } => {
                if samples.len() > budget.max(64) {
                    samples.truncate(budget.max(64));
                }
            }
            BufferRequest::Read { num_frames, .. } => {
                if let Some(n) = num_frames {
                    *n = (*n).min(budget.max(64));
                }
            }
        }
    }

    pub fn alloc_buffer(&mut self, req_builder: impl FnOnce(usize) -> BufferRequest) -> usize {
        if self.buffer_requests.len() >= MAX_BUFFERS {
            return MAX_BUFFERS - 1;
        }
        let used_samples: usize = self.buffer_requests.iter().fold(0usize, |acc, r| {
            acc.saturating_add(Self::buffer_request_samples(r))
        });
        let remaining = MAX_TOTAL_BUFFER_SAMPLES.saturating_sub(used_samples);
        let bufnum = self.next_bufnum;
        self.next_bufnum += 1;
        let mut req = req_builder(bufnum);
        Self::clamp_buffer_request(&mut req, remaining);
        self.buffer_requests.push(req);
        bufnum
    }

    /// Replace an existing allocated buffer request in-place (for `~buf.sine1(...)` / `~buf.cheby(...)`).
    pub fn replace_buffer(&mut self, bufnum: usize, mut req: BufferRequest) {
        let used_other: usize = self
            .buffer_requests
            .iter()
            .filter(|r| r.bufnum() != bufnum)
            .fold(0usize, |acc, r| {
                acc.saturating_add(Self::buffer_request_samples(r))
            });
        let remaining = MAX_TOTAL_BUFFER_SAMPLES.saturating_sub(used_other);
        Self::clamp_buffer_request(&mut req, remaining);
        if let Some(existing) = self
            .buffer_requests
            .iter_mut()
            .find(|r| r.bufnum() == bufnum)
        {
            *existing = req;
        }
    }

    pub fn buffer_frames(&self, bufnum: usize) -> usize {
        self.buffer_requests
            .iter()
            .find(|r| r.bufnum() == bufnum)
            .map_or(2048, |r| match r {
                BufferRequest::Alloc { frames, .. }
                | BufferRequest::SineTable { frames, .. }
                | BufferRequest::ChebyTable { frames, .. } => *frames,
                BufferRequest::Collection { samples, .. } => samples.len().max(64),
                BufferRequest::Read { num_frames, .. } => num_frames.unwrap_or(2048),
            })
    }

    /// Insert `node_id` into the real server group tree following exact SuperCollider
    /// `addToHead` / `addToTail` / `addBefore` / `addAfter` / `replace` semantics.
    fn insert_into_tree(&mut self, node_id: usize, target_id: Option<usize>, action: AddAction) {
        let target = target_id.unwrap_or(1);
        match action {
            AddAction::AddToHead => {
                let parent = if self.group_children.contains_key(&target) {
                    target
                } else {
                    self.parent_of.get(&target).copied().unwrap_or(1)
                };
                if let Some(grp) = self.group_children.get_mut(&parent) {
                    grp.children.insert(0, node_id);
                }
                self.parent_of.insert(node_id, parent);
            }
            AddAction::AddToTail => {
                let parent = if self.group_children.contains_key(&target) {
                    target
                } else {
                    self.parent_of.get(&target).copied().unwrap_or(1)
                };
                if let Some(grp) = self.group_children.get_mut(&parent) {
                    grp.children.push(node_id);
                }
                self.parent_of.insert(node_id, parent);
            }
            AddAction::AddBefore | AddAction::AddAfter | AddAction::Replace => {
                let parent = self.parent_of.get(&target).copied().unwrap_or(1);
                if let Some(grp) = self.group_children.get_mut(&parent) {
                    if let Some(pos) = grp.children.iter().position(|&c| c == target) {
                        match action {
                            AddAction::AddBefore => grp.children.insert(pos, node_id),
                            AddAction::AddAfter => grp.children.insert(pos + 1, node_id),
                            AddAction::Replace => grp.children[pos] = node_id,
                            _ => {}
                        }
                    } else if action == AddAction::AddBefore {
                        grp.children.insert(0, node_id);
                    } else {
                        grp.children.push(node_id);
                    }
                }
                self.parent_of.insert(node_id, parent);
            }
        }
        self.recompute_tree_orders();
    }

    /// Notes the source of the proxy `name`. With its first source a proxy starts to play, at
    /// the tail of the default group.
    pub(crate) fn place_proxy(&mut self, name: &str, channels: usize) {
        if let Some(proxy) = self.proxies.get_mut(name) {
            proxy.channels = channels;
            return;
        }
        let node = self.next_node_id;
        self.next_node_id += 1;
        self.insert_into_tree(node, None, AddAction::AddToTail);
        self.proxies
            .insert(name.to_owned(), Proxy { node, channels });
    }

    /// The child of the default group that is `node` or holds it.
    pub(crate) fn default_group_branch(&self, node: usize) -> usize {
        std::iter::successors(Some(node), |id| {
            self.parent_of
                .get(id)
                .copied()
                .filter(|&parent| parent != 1)
        })
        .last()
        .unwrap_or(node)
    }

    /// Moves each child of the default group that runs before one of its `sources` behind
    /// them. The nodes of a loop keep the order of the tree.
    pub(crate) fn run_behind_sources(&mut self, sources: &HashMap<usize, HashSet<usize>>) {
        let Some(root) = self.group_children.get_mut(&1) else {
            return;
        };
        let mut waiting = std::mem::take(&mut root.children);
        let mut not_placed: HashSet<usize> = waiting.iter().copied().collect();
        while !waiting.is_empty() {
            let ready = waiting.iter().position(|node| {
                sources
                    .get(node)
                    .is_none_or(|from| from.iter().all(|s| s == node || !not_placed.contains(s)))
            });
            let node = waiting.remove(ready.unwrap_or(0));
            not_placed.remove(&node);
            root.children.push(node);
        }
    }

    /// The place of each node in the order in which nodes run: depth first through the tree.
    /// No other rule decides the order of two nodes.
    pub(crate) fn node_orders(&self) -> HashMap<usize, i32> {
        let mut flat = Vec::new();
        self.flatten_group(1, &mut flat, 0);
        flat.into_iter().zip(0..).collect()
    }

    fn recompute_tree_orders(&mut self) {
        for (id, order) in self.node_orders() {
            if let Some(g) = self.groups.get_mut(&id) {
                g.order = order;
            }
            if let Some(s) = self.synths.get_mut(&id) {
                s.order = order;
            }
        }
    }

    fn flatten_group(&self, group_id: usize, out: &mut Vec<usize>, depth: usize) {
        if depth > 32 {
            return;
        }
        out.push(group_id);
        if let Some(entry) = self.group_children.get(&group_id) {
            for &child in &entry.children {
                if self.group_children.contains_key(&child) {
                    self.flatten_group(child, out, depth + 1);
                } else {
                    out.push(child);
                }
            }
        }
    }

    pub fn create_group(&mut self, target_id: Option<usize>, action: AddAction) -> GroupHandle {
        let id = self.next_node_id;
        self.next_node_id += 1;
        let handle = GroupHandle { id, order: 0 };
        // Over the limit the group stays out of the tree, so its synths go to the root group.
        if self.groups.len() >= MAX_GROUPS {
            return handle;
        }
        self.groups.insert(id, handle);
        self.group_children.insert(
            id,
            GroupChildren {
                children: Vec::new(),
            },
        );
        self.insert_into_tree(id, target_id, action);
        self.groups
            .get(&id)
            .cloned()
            .unwrap_or(GroupHandle { id, order: 0 })
    }

    pub fn create_synth(
        &mut self,
        synth_name: String,
        graph: SynthGraph,
        params: Vec<(String, f64)>,
        target_id: Option<usize>,
        action: AddAction,
    ) -> usize {
        self.insert_synth(
            synth_name,
            SynthSource::Def,
            graph,
            params,
            target_id,
            action,
        )
    }

    /// Name of the definition that the next `{ ... }.play` makes.
    pub(crate) fn next_function_name(&self) -> String {
        let functions = self
            .synths
            .values()
            .filter(|s| s.source != SynthSource::Def);
        format!("temp__{}", functions.count())
    }

    /// `{ ... }.play`.
    pub(crate) fn create_function_synth(
        &mut self,
        def: SynthDef,
        has_out: bool,
        params: Vec<(String, f64)>,
        target_id: Option<usize>,
        action: AddAction,
    ) -> usize {
        let source = SynthSource::Function { has_out };
        self.insert_synth(def.name, source, def.graph, params, target_id, action)
    }

    /// The synth of a `SynthDef` that started last.
    pub(crate) fn newest_def_synth(&self) -> Option<usize> {
        self.synths
            .values()
            .filter(|s| s.source == SynthSource::Def)
            .map(|s| s.id)
            .max()
    }

    fn insert_synth(
        &mut self,
        synth_name: String,
        source: SynthSource,
        graph: SynthGraph,
        mut params: Vec<(String, f64)>,
        target_id: Option<usize>,
        action: AddAction,
    ) -> usize {
        let id = self.next_node_id;
        self.next_node_id += 1;
        if self.synths.len() >= MAX_PERSISTENT_NODES {
            let mut freed_any = false;
            self.synths.retain(|node_id, s| {
                let keep = s.state != NodeState::Freed;
                if !keep {
                    freed_any = true;
                    if let Some(parent) = self.parent_of.remove(node_id)
                        && let Some(grp) = self.group_children.get_mut(&parent)
                    {
                        grp.children.retain(|c| c != node_id);
                    }
                }
                keep
            });
            if !freed_any || self.synths.len() >= MAX_PERSISTENT_NODES {
                return id;
            }
        }
        params.truncate(MAX_NODE_PARAMS);
        let handle = SynthNodeHandle {
            id,
            synth_name,
            source,
            graph,
            params,
            order: 0,
            state: NodeState::Running,
        };
        self.synths.insert(id, handle);
        self.insert_into_tree(id, target_id, action);
        id
    }

    /// The synth `id`, or every synth below the group `id`.
    fn synths_at(&mut self, id: usize) -> impl Iterator<Item = &mut SynthNodeHandle> {
        let parent_of = &self.parent_of;
        self.synths.values_mut().filter(move |node| {
            std::iter::successors(Some(node.id), |id| parent_of.get(id).copied()).any(|n| n == id)
        })
    }

    pub fn set_synth_params(&mut self, id: usize, updates: &[(String, f64)]) {
        for node in self.synths_at(id) {
            for (k, v) in updates {
                if let Some(existing) = node.params.iter_mut().find(|(name, _)| name == k) {
                    existing.1 = *v;
                } else if node.params.len() < MAX_NODE_PARAMS {
                    node.params.push((k.clone(), *v));
                }
            }
        }
    }

    pub fn release_synth(&mut self, id: usize) {
        for node in self.synths_at(id) {
            if node.source == (SynthSource::Function { has_out: false }) {
                node.state = NodeState::Freed;
                continue;
            }
            if node.state == NodeState::Running {
                node.state = NodeState::Released;
            }
            if let Some(g) = node.params.iter_mut().find(|(name, _)| name == "gate") {
                g.1 = 0.0;
            } else {
                node.params.push(("gate".to_owned(), 0.0));
            }
        }
    }

    pub fn free_synth(&mut self, id: usize) {
        for node in self.synths_at(id) {
            node.state = NodeState::Freed;
        }
    }

    /// Convert all live (non-freed) imperative server synths into tree-ordered
    /// `PersistentNodeSpec`s for `ScVoiceEngine`.
    pub fn active_persistent_nodes(&self) -> Vec<PersistentNodeSpec> {
        let mut nodes: Vec<(usize, i32)> = self.node_orders().into_iter().collect();
        nodes.sort_unstable_by_key(|&(_, order)| order);
        let mut out = Vec::new();
        for (id, order) in nodes {
            if let Some(s) = self.synths.get(&id)
                && s.state != NodeState::Freed
            {
                out.push(PersistentNodeSpec {
                    name: Some(s.synth_name.clone()),
                    graph: s.graph.clone(),
                    previous_graph: None,
                    filters: Vec::new(),
                    params: s.params.clone(),
                    gain: 1.0,
                    fade_time_secs: 0.0,
                    order,
                });
                if out.len() >= MAX_PERSISTENT_NODES {
                    break;
                }
            }
        }
        out
    }
}
/// Helper operations for `sclang` SequenceableCollection methods on generic vectors.
pub fn lace<T: Clone>(arrays: &[Vec<T>], length: Option<usize>) -> Vec<T> {
    if arrays.is_empty() {
        return Vec::new();
    }
    let max_len = arrays.iter().map(Vec::len).max().unwrap_or(0);
    if max_len == 0 {
        return Vec::new();
    }
    let total = length
        .unwrap_or_else(|| max_len.saturating_mul(arrays.len()))
        .min(1024);
    let mut out = Vec::with_capacity(total);
    let mut i = 0usize;
    while out.len() < total {
        let sub = &arrays[i % arrays.len()];
        if !sub.is_empty() {
            let elem_idx = (i / arrays.len()) % sub.len();
            out.push(sub[elem_idx].clone());
        }
        i += 1;
        if i > total.saturating_mul(4) {
            break;
        }
    }
    out
}

pub fn clump<T: Clone>(items: &[T], size: usize) -> Vec<Vec<T>> {
    let n = size.max(1);
    items.chunks(n).map(|c| c.to_vec()).collect()
}

pub fn flop<T: Clone>(rows: &[Vec<T>]) -> Vec<Vec<T>> {
    if rows.is_empty() {
        return Vec::new();
    }
    let max_len = rows.iter().map(Vec::len).max().unwrap_or(0);
    if max_len == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(max_len);
    for col in 0..max_len {
        let mut tuple = Vec::with_capacity(rows.len());
        for row in rows {
            if !row.is_empty() {
                tuple.push(row[col % row.len()].clone());
            }
        }
        out.push(tuple);
    }
    out
}

pub fn scramble<T: Clone>(items: &[T], rng: &mut PatRng) -> Vec<T> {
    let mut out = items.to_vec();
    for i in (1..out.len()).rev() {
        let j = rng.index(i + 1);
        out.swap(i, j);
    }
    out
}

pub fn mirror<T: Clone>(items: &[T]) -> Vec<T> {
    if items.len() <= 1 {
        return items.to_vec();
    }
    let mut out = Vec::with_capacity(items.len().saturating_mul(2).saturating_sub(1));
    out.extend_from_slice(items);
    for item in items[..items.len() - 1].iter().rev() {
        out.push(item.clone());
    }
    out
}

pub fn pyramid<T: Clone>(items: &[T]) -> Vec<T> {
    let mut out = Vec::new();
    for end in 1..=items.len() {
        out.extend_from_slice(&items[..end]);
        if out.len() >= 1024 {
            out.truncate(1024);
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_bus_and_group_ordering_respects_add_actions() {
        let mut srv = ServerState::default();
        let fx_bus = srv.alloc_audio_bus(2);
        assert_eq!(fx_bus.index, 2);
        assert!(!fx_bus.is_control);

        let src_grp = srv.create_group(None, AddAction::AddToHead);
        let fx_grp = srv.create_group(Some(src_grp.id), AddAction::AddAfter);
        assert!(fx_grp.order > src_grp.order);

        let s1 = srv.create_synth(
            "source".to_owned(),
            SynthGraph::new(),
            vec![("out".to_owned(), fx_bus.index as f64)],
            Some(src_grp.id),
            AddAction::AddToHead,
        );
        let s2 = srv.create_synth(
            "fx".to_owned(),
            SynthGraph::new(),
            vec![("in".to_owned(), fx_bus.index as f64)],
            Some(fx_grp.id),
            AddAction::AddToTail,
        );
        srv.set_synth_params(s1, &[("freq".to_owned(), 220.0)]);
        let ordered = srv.active_persistent_nodes();
        assert_eq!(ordered.len(), 2);
        assert!(ordered[0].order < ordered[1].order);

        srv.free_synth(s2);
        assert_eq!(srv.active_persistent_nodes().len(), 1);
    }

    #[test]
    fn scale_and_tuning_and_collection_helpers() {
        let scale = ScScale::from_name("dorian");
        assert_eq!(scale.degree_to_semitone(0.0), 0.0);
        assert_eq!(scale.degree_to_semitone(5.0), 9.0); // raised 6th in Dorian

        let just = ScTuning::from_name("just");
        assert!((just.step_to_semitone(7.0) - 7.0196).abs() < 1e-3);

        assert_eq!(lace(&[vec![1, 2], vec![10, 20]], None), vec![1, 10, 2, 20]);
        assert_eq!(
            clump(&[1, 2, 3, 4, 5], 2),
            vec![vec![1, 2], vec![3, 4], vec![5]]
        );
        assert_eq!(
            flop(&[vec![1, 2], vec![10, 20, 30]]),
            vec![vec![1, 10], vec![2, 20], vec![1, 30]]
        );
        assert_eq!(mirror(&[1, 2, 3]), vec![1, 2, 3, 2, 1]);
    }
}
