use std::collections::{BTreeMap, BTreeSet};

use super::*;
use crate::dsp::{MAX_AUDIO_BUSES, MAX_CONTROL_BUSES};
use crate::server::MAX_PERSISTENT_NODES;
use crate::ugen::{BUS_CHANNELS, UgenNode};

/// Name prefix of the synth that a `\set` slot of a proxy plays. With the `::` it cannot be the
/// name of a `SynthDef(\ident, ...)`.
pub(super) const NDEF_SYNTH: &str = "::ndef::";

/// The rate, channel and proxy name of a control that stands for `Ndef(\name).ar` or `.kr`
/// until the proxies have their buses.
pub(super) fn parse_ndef_marker(param_name: &str) -> Option<(bool, usize, String)> {
    let (is_control, rest) = if let Some(r) = param_name.strip_prefix("__ndef_kr_") {
        (true, r)
    } else {
        let r = param_name.strip_prefix("__ndef_ar_")?;
        (false, r)
    };
    let (ch_str, src_name) = rest.split_once('_')?;
    let ch = ch_str.parse::<usize>().ok()?;
    if ch >= 16 {
        return None;
    }
    Some((is_control, ch, src_name.to_owned()))
}

/// The channel of the control that `<>>` feeds, if `param_name` is one of its channels.
fn input_channel(param_name: &str) -> Option<usize> {
    let rest = param_name
        .strip_prefix("input")
        .or_else(|| param_name.strip_prefix("in"))?;
    if rest.is_empty() {
        return Some(0);
    }
    rest.strip_prefix('_')?.parse().ok()
}

/// A bit for each control bus and, above those, one for each audio bus.
pub(super) type BusSet = u128;

const ALL_CONTROL_BUSES: BusSet = (1 << MAX_CONTROL_BUSES) - 1;

/// The set of the buses `(is_control, index)`. An index that is only known while the synth
/// plays can be any bus.
pub(super) fn bus_set(buses: impl IntoIterator<Item = (bool, Option<usize>)>) -> BusSet {
    buses
        .into_iter()
        .map(|(is_control, bus)| match (is_control, bus) {
            (true, Some(bus)) => 1 << (bus % MAX_CONTROL_BUSES),
            (true, None) => ALL_CONTROL_BUSES,
            (false, Some(bus)) => 1 << (MAX_CONTROL_BUSES + bus % MAX_AUDIO_BUSES),
            (false, None) => ((1 << MAX_AUDIO_BUSES) - 1) << MAX_CONTROL_BUSES,
        })
        .fold(0, |set, bus| set | bus)
}

fn node_reads(node: &PersistentNodeSpec) -> BusSet {
    bus_set(
        node.graphs()
            .flat_map(|graph| graph.bus_reads(&node.params)),
    )
}

fn node_writes(node: &PersistentNodeSpec) -> BusSet {
    bus_set(
        node.graphs()
            .flat_map(|graph| graph.bus_writes(&node.params)),
    )
}

/// The control buses and the audio buses of proxies that a program reads.
pub(super) fn program_reads(program: &ScProgramSpec) -> BusSet {
    // An event can set every control, so a control as the index can be any bus.
    let names = program.param_names.iter();
    let by_event: Vec<(String, f64)> = names.map(|name| (name.clone(), f64::NAN)).collect();
    let voices = program.synth_def.iter().map(|def| &def.graph);
    let voices = voices.chain(&program.post_filters).map(|graph| {
        let proxies = graph.proxy_buses().map(|bus| (false, Some(bus)));
        bus_set(graph.bus_reads(&by_event)) & ALL_CONTROL_BUSES | bus_set(proxies)
    });
    // An effect can play in other programs as well, where the same proxy would sound again.
    let effects = program.persistent_nodes.iter();
    voices
        .chain(effects.map(|node| node_reads(node) & ALL_CONTROL_BUSES))
        .fold(0, |set, buses| set | buses)
}

impl ProgramCompiler {
    /// Gives `Ndef(\name)` its source. A proxy that had none takes its place in the tree.
    pub(super) fn set_ndef_graph(
        &mut self,
        name: &str,
        graph: SynthGraph,
        span: Span,
    ) -> Result<(), Diagnostic> {
        let entry = self.jit.ensure_ndef(name, span)?;
        self.server.place_proxy(name, graph.outputs.len());
        entry.graph = Some(graph);
        Ok(())
    }

    /// The place of a function when `play` names none: the head of the default group, or behind
    /// the last node that writes a bus or a proxy that the function reads. So a score can start
    /// the source first.
    pub(super) fn function_place(
        &self,
        graph: &SynthGraph,
        params: &[(String, f64)],
    ) -> (Option<usize>, AddAction) {
        let reads = bus_set(graph.bus_reads(params));
        let writes_one = |graph: &SynthGraph, params: &[(String, f64)]| {
            bus_set(graph.bus_writes(params)) & reads != 0
        };
        let read_proxies: Vec<String> = graph
            .nodes
            .iter()
            .filter_map(|node| match &node.op {
                UgenOp::Param { name, .. } => parse_ndef_marker(name).map(|(_, _, src)| src),
                _ => None,
            })
            .collect();
        let synths = self
            .server
            .synths
            .values()
            .filter(|s| s.state != NodeState::Freed && writes_one(&s.graph, &s.params))
            .map(|s| s.id);
        let proxies = self
            .jit
            .ndefs
            .values()
            .filter(|entry| {
                read_proxies.contains(&entry.name)
                    || entry.graph.as_ref().is_some_and(|graph| {
                        (entry.playing || graph.writes_explicit_bus)
                            && writes_one(graph, &entry.params)
                    })
            })
            .filter_map(|entry| Some(self.server.proxies.get(&entry.name)?.node));
        let orders = self.server.node_orders();
        let last = synths
            .chain(proxies)
            .max_by_key(|node| orders.get(node).copied());
        match last {
            Some(source) => (
                Some(self.server.default_group_branch(source)),
                AddAction::AddAfter,
            ),
            None => (None, AddAction::AddToHead),
        }
    }

    /// Gives the program of each `\set` slot the filters and the values of its proxy.
    pub(super) fn finish_ndef_programs(&mut self) {
        for program in &mut self.programs {
            if let Some(def) = &mut program.synth_def
                && let Some(name) = def.name.strip_prefix(NDEF_SYNTH)
                && let Some(entry) = self.jit.ndefs.get(name)
            {
                def.graph.set_defaults(&entry.params);
                program.post_filters = entry.filters.iter().map(|(_, g)| g.clone()).collect();
                for filter in &mut program.post_filters {
                    filter.set_defaults(&entry.params);
                }
            }
        }
    }

    /// Gives the program of each pattern copies of the nodes that write what its synths read,
    /// also through other nodes, because a program has buses of its own.
    pub(super) fn add_sources(&mut self, playing: &[PersistentNodeSpec]) -> Result<(), Diagnostic> {
        // A proxy feeds its readers also when it does not play.
        let silent: Vec<PersistentNodeSpec> = self
            .jit
            .ndefs
            .values()
            .filter(|entry| !entry.playing)
            .filter_map(|entry| entry.to_persistent_node())
            .collect();
        // The place in the node tree. It is different for each node.
        let mut nodes: BTreeMap<i32, (&PersistentNodeSpec, BusSet, BusSet)> = BTreeMap::new();
        for node in playing.iter().chain(&silent) {
            nodes.insert(node.order, (node, node_reads(node), node_writes(node)));
        }
        for program in &mut self.programs {
            // The nodes behind the pattern run in the program already, and so does the proxy
            // whose events it plays.
            let mut there: BTreeSet<i32> =
                program.persistent_nodes.iter().map(|n| n.order).collect();
            if let Some(name) = program
                .synth_def
                .as_ref()
                .and_then(|def| def.name.strip_prefix(NDEF_SYNTH))
                && let Some(proxy) = self.jit.ndefs.get(name)
            {
                there.insert(proxy.order);
            }
            let mut wanted = program_reads(program);
            let mut found = BTreeMap::new();
            while let Some((&order, &(node, reads, _))) = nodes
                .iter()
                .find(|(order, (_, _, writes))| writes & wanted != 0 && !there.contains(order))
            {
                there.insert(order);
                found.insert(order, node);
                wanted |= reads;
            }
            if found.is_empty() {
                continue;
            }
            if found.len() + program.persistent_nodes.len() > MAX_PERSISTENT_NODES {
                return Err(Diagnostic {
                    message: format!(
                        "supercollider: the synths of a pattern read more than \
                         {MAX_PERSISTENT_NODES} other nodes"
                    ),
                    offset: None,
                });
            }
            program.sources = found.len();
            let sources = found.into_values().cloned();
            program.persistent_nodes.splice(0..0, sources);
        }
        Ok(())
    }

    pub(super) fn apply_ndef_routing(&mut self) {
        let mut routed_sources: Vec<(String, usize)> = self
            .jit
            .ndefs
            .values()
            .filter_map(|e| e.routed_out_bus.map(|b| (e.name.clone(), b)))
            .collect();
        routed_sources.sort();
        for (name, bus) in routed_sources {
            if let Some(entry) = self.jit.ndefs.get_mut(&name)
                && let Some(graph) = &mut entry.graph
                && !graph.writes_explicit_bus
                && !graph.outputs.is_empty()
                && graph.push_outputs(bus, BUS_CHANNELS, false, BusOutMode::Replace)
            {
                graph.writes_explicit_bus = true;
            }
        }
        let mut routed_dests: Vec<(String, usize)> = self
            .jit
            .ndefs
            .values()
            .filter_map(|e| e.routed_in_bus.map(|b| (e.name.clone(), b)))
            .collect();
        routed_dests.sort();
        for (name, bus) in routed_dests {
            if let Some(entry) = self.jit.ndefs.get_mut(&name)
                && let Some(graph) = &mut entry.graph
            {
                for node in &mut graph.nodes {
                    if let UgenOp::Param { name, .. } = &node.op
                        && let Some(channel) = input_channel(name)
                    {
                        node.rate = Rate::Audio;
                        node.op = UgenOp::InBus {
                            bus,
                            channel: channel % BUS_CHANNELS,
                            is_control: false,
                        };
                    }
                }
            }
        }

        // Resolve cross-proxy `Ndef.kr(\src, ch)` / `Ndef.ar(\src, ch)` references across all
        // Ndef graphs and the graphs of synths, allocating private control/audio buses and
        // ordering each source before its consumers.
        let mut allocated_buses: HashMap<(String, bool), (usize, usize)> = HashMap::new();
        let mut bus_channels_needed: BTreeMap<(String, bool), (usize, bool)> = BTreeMap::new();
        let mut consumer_deps: Vec<(String, String)> = Vec::new();
        let mut synth_deps: Vec<(usize, String)> = Vec::new();
        let mut active_ndefs: BTreeSet<String> = self
            .jit
            .ndefs
            .values()
            .filter(|e| e.playing)
            .map(|e| e.name.clone())
            .collect();

        // Pass 1: discover every `(src_name, is_control)` referenced, max channel count and
        // whether only patterns read it, in deterministic sorted order.
        let mut read_proxy = |node: &UgenNode, by_pattern: bool| {
            let UgenOp::Param { name, .. } = &node.op else {
                return None;
            };
            let (is_ctrl, ch, src_name) = parse_ndef_marker(name)?;
            let (channels, _) = bus_channels_needed
                .entry((src_name.clone(), is_ctrl))
                .or_insert((1, by_pattern));
            *channels = (*channels).max(ch.saturating_add(1));
            Some(src_name)
        };
        let mut ndef_names: Vec<String> = self.jit.ndefs.keys().cloned().collect();
        ndef_names.sort();
        for consumer_name in &ndef_names {
            let Some(entry) = self.jit.ndefs.get(consumer_name) else {
                continue;
            };
            let filters = entry.filters.iter().map(|(_, graph)| graph);
            for node in entry.graph.iter().chain(filters).flat_map(|g| &g.nodes) {
                if let Some(src_name) = read_proxy(node, false) {
                    consumer_deps.push((consumer_name.clone(), src_name));
                }
            }
        }
        for synth in self.server.synths.values() {
            if synth.state == NodeState::Freed {
                continue;
            }
            for node in &synth.graph.nodes {
                if let Some(src_name) = read_proxy(node, false) {
                    active_ndefs.insert(src_name.clone());
                    synth_deps.push((synth.id, src_name));
                }
            }
        }
        // The program of a pattern gets copies of its sources, so these need not play.
        for def in self.programs.iter().filter_map(|p| p.synth_def.as_ref()) {
            for node in &def.graph.nodes {
                read_proxy(node, true);
            }
        }
        // Only activate referenced source `Ndef`s that feed a playing consumer.
        let mut changed = true;
        while changed {
            changed = false;
            for (consumer_name, src_name) in &consumer_deps {
                if active_ndefs.contains(consumer_name) && active_ndefs.insert(src_name.clone()) {
                    changed = true;
                }
            }
        }

        // Pass 2: allocate buses deterministically and attach `OutBus` writers to each source `Ndef`.
        // The proxies that only patterns read come last, so that they do not take the last free
        // bus from another one.
        let mut needed: Vec<_> = bus_channels_needed.into_iter().collect();
        needed.sort_by_key(|(_, (_, by_pattern))| *by_pattern);
        for ((src_name, is_ctrl), (ch_count, _)) in needed {
            let bus = if is_ctrl {
                self.server.alloc_control_bus(ch_count.clamp(1, 16))
            } else {
                self.server.alloc_audio_bus(ch_count.clamp(1, 2))
            };
            allocated_buses.insert((src_name.clone(), is_ctrl), (bus.index, bus.channels));

            if let Some(entry) = self.jit.ndefs.get_mut(&src_name)
                && let Some(graph) = &mut entry.graph
                && !graph.outputs.is_empty()
            {
                let was_playing = entry.playing;
                if active_ndefs.contains(&src_name) {
                    entry.playing = true;
                }
                if graph.push_outputs(bus.index, bus.channels, is_ctrl, BusOutMode::Replace) {
                    // Source was also `.play`ed to speakers. Emit explicit bus 0 output too
                    // so `OutBus` to private bus does not mute speaker output.
                    if !was_playing
                        || !graph.writes_explicit_bus
                            && !is_ctrl
                            && graph.push_outputs(0, BUS_CHANNELS, false, BusOutMode::Add)
                    {
                        graph.writes_explicit_bus = true;
                    }
                }
            }
        }

        // A node that reads a proxy runs behind it, through chains of any length.
        let node_of = |name: &str| Some(self.server.proxies.get(name)?.node);
        let mut reads: Vec<(Option<usize>, Option<usize>)> = Vec::new();
        for (consumer_name, src_name) in &consumer_deps {
            reads.push((node_of(consumer_name), node_of(src_name)));
        }
        // The branch of the default group moves as a whole, so a group keeps its own order.
        for (id, src_name) in &synth_deps {
            let branch = self.server.default_group_branch(*id);
            reads.push((Some(branch), node_of(src_name)));
        }
        for src in self.jit.ndefs.values() {
            for dst in self.jit.ndefs.values() {
                if src.routed_out_bus.is_some() && dst.routed_in_bus == src.routed_out_bus {
                    reads.push((node_of(&dst.name), node_of(&src.name)));
                }
            }
        }
        let mut sources: HashMap<usize, HashSet<usize>> = HashMap::new();
        for (reader, source) in reads {
            if let (Some(reader), Some(source)) = (reader, source) {
                sources.entry(reader).or_default().insert(source);
            }
        }
        self.server.run_behind_sources(&sources);
        let orders = self.server.node_orders();
        for (name, proxy) in &self.server.proxies {
            if let Some(entry) = self.jit.ndefs.get_mut(name)
                && let Some(order) = orders.get(&proxy.node)
            {
                entry.order = *order;
            }
        }

        // Pass 3: rewrite all `__ndef_kr_*` / `__ndef_ar_*` placeholder params to `UgenOp::InBus`.
        let rewrite_graph = |graph: &mut SynthGraph| {
            for node in &mut graph.nodes {
                if let UgenOp::Param { name, .. } = &node.op
                    && let Some((is_ctrl, ch, src_name)) = parse_ndef_marker(name)
                    && let Some(&(bus_idx, bus_ch)) = allocated_buses.get(&(src_name, is_ctrl))
                {
                    node.rate = if is_ctrl { Rate::Control } else { Rate::Audio };
                    node.op = UgenOp::InBus {
                        bus: bus_idx,
                        channel: ch % bus_ch.max(1),
                        is_control: is_ctrl,
                    };
                }
            }
        };

        for entry in self.jit.ndefs.values_mut() {
            let filters = entry.filters.iter_mut().map(|(_, graph)| graph);
            entry
                .graph
                .iter_mut()
                .chain(filters)
                .for_each(rewrite_graph);
        }
        for synth in self.server.synths.values_mut() {
            rewrite_graph(&mut synth.graph);
        }
        for program in &mut self.programs {
            if let Some(def) = &mut program.synth_def {
                rewrite_graph(&mut def.graph);
            }
        }
    }
}
