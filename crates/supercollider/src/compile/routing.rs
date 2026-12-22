use std::collections::{BTreeMap, BTreeSet};

use super::*;

/// Name prefix of the synth that a `\set` slot of a proxy plays. With the `::` it cannot be the
/// name of a `SynthDef(\ident, ...)`.
pub(super) const NDEF_SYNTH: &str = "::ndef::";

/// The rate, channel and proxy name of a control that stands for `Ndef(\name).ar` or `.kr`
/// until the proxies have their buses.
fn parse_ndef_marker(param_name: &str) -> Option<(bool, usize, String)> {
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
        let reads = graph.bus_reads(params);
        let writes_one = |graph: &SynthGraph, params: &[(String, f64)]| {
            graph.bus_writes(params).iter().any(|&(is_control, bus)| {
                reads.iter().any(|&(read_control, read)| {
                    is_control == read_control && (bus == read || bus.is_none() || read.is_none())
                })
            })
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
            {
                let channels = graph.outputs.len().min(2);
                if graph.push_outputs(bus, channels, false, BusOutMode::Replace) {
                    graph.writes_explicit_bus = true;
                }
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
                // Rewrite any `Param { name: "in" }` node to `InBus` using the fixed bus index.
                let mut in_ch = 0usize;
                for idx in 0..graph.nodes.len() {
                    let is_in_param = matches!(
                        &graph.nodes[idx].op,
                        UgenOp::Param { name, .. } if name == "in" || name == "input"
                    );
                    if is_in_param {
                        graph.nodes[idx].rate = Rate::Audio;
                        graph.nodes[idx].op = UgenOp::InBus {
                            bus,
                            channel: in_ch & 1,
                            is_control: false,
                        };
                        in_ch += 1;
                    }
                }
            }
        }

        // Resolve cross-proxy `Ndef.kr(\src, ch)` / `Ndef.ar(\src, ch)` references across all
        // Ndef graphs and the graphs of synths, allocating private control/audio buses and
        // ordering each source before its consumers.
        let mut allocated_buses: HashMap<(String, bool), (usize, usize)> = HashMap::new();
        let mut bus_channels_needed: BTreeMap<(String, bool), usize> = BTreeMap::new();
        let mut consumer_deps: Vec<(String, String)> = Vec::new();
        let mut synth_deps: Vec<(usize, String)> = Vec::new();
        let mut active_ndefs: BTreeSet<String> = self
            .jit
            .ndefs
            .values()
            .filter(|e| e.playing)
            .map(|e| e.name.clone())
            .collect();

        // Pass 1: discover every `(src_name, is_control)` referenced and max channel count
        // in deterministic sorted order.
        let mut ndef_names: Vec<String> = self.jit.ndefs.keys().cloned().collect();
        ndef_names.sort();
        for consumer_name in &ndef_names {
            let Some(entry) = self.jit.ndefs.get(consumer_name) else {
                continue;
            };
            let filters = entry.filters.iter().map(|(_, graph)| graph);
            for node in entry.graph.iter().chain(filters).flat_map(|g| &g.nodes) {
                if let UgenOp::Param { name, .. } = &node.op
                    && let Some((is_ctrl, ch, src_name)) = parse_ndef_marker(name)
                {
                    let entry = bus_channels_needed
                        .entry((src_name.clone(), is_ctrl))
                        .or_insert(1);
                    *entry = (*entry).max(ch.saturating_add(1));
                    consumer_deps.push((consumer_name.clone(), src_name));
                }
            }
        }
        for synth in self.server.synths.values() {
            if synth.state == NodeState::Freed {
                continue;
            }
            for node in &synth.graph.nodes {
                if let UgenOp::Param { name, .. } = &node.op
                    && let Some((is_ctrl, ch, src_name)) = parse_ndef_marker(name)
                {
                    let entry = bus_channels_needed
                        .entry((src_name.clone(), is_ctrl))
                        .or_insert(1);
                    *entry = (*entry).max(ch.saturating_add(1));
                    active_ndefs.insert(src_name.clone());
                    synth_deps.push((synth.id, src_name));
                }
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
        for ((src_name, is_ctrl), ch_count) in bus_channels_needed {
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
                    let channels = graph.outputs.len().min(2);
                    // Source was also `.play`ed to speakers. Emit explicit bus 0 output too
                    // so `OutBus` to private bus does not mute speaker output.
                    if !was_playing
                        || !graph.writes_explicit_bus
                            && !is_ctrl
                            && graph.push_outputs(0, channels, false, BusOutMode::Add)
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
    }
}
