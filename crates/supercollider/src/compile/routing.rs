use std::collections::{BTreeMap, BTreeSet};

use super::*;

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
        if entry.graph.replace(graph).is_none() {
            self.server.place_proxy(name);
        }
        Ok(())
    }

    /// `{ ... }.play`, a synth at the head of the default group. When it reads a bus or a proxy
    /// that already plays, it goes behind the last one, so that a score can name a source first.
    pub(super) fn add_function(&mut self, graph: SynthGraph) {
        let reads = graph.bus_reads(&[]);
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
        let functions = self
            .inline_persistent
            .iter()
            .filter(|(_, spec)| writes_one(&spec.graph, &spec.params))
            .map(|(node, _)| *node);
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
            .filter_map(|entry| self.server.proxies.get(&entry.name).copied());
        let orders = self.server.node_orders();
        let last = functions
            .chain(synths)
            .chain(proxies)
            .max_by_key(|node| orders.get(node).copied());
        let node = match last {
            Some(source) => {
                let branch = self.server.default_group_branch(source);
                self.server.place_node(Some(branch), AddAction::AddAfter)
            }
            None => self.server.place_node(None, AddAction::AddToHead),
        };
        let name = format!("temp__{}", self.inline_persistent.len());
        self.post(format!("-> Synth('{name}')"));
        self.inline_persistent.push((
            node,
            PersistentNodeSpec {
                name: Some(name),
                graph,
                previous_graph: None,
                filters: Vec::new(),
                params: Vec::new(),
                gain: 1.0,
                fade_time_secs: 0.0,
                order: 0,
            },
        ));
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
                let outs = graph.outputs.clone();
                if let Ok(b_node) = graph.push(Rate::Scalar, UgenOp::Const(bus as f64)) {
                    for (ch, out_id) in outs.into_iter().take(2).enumerate() {
                        let _ = graph.push(
                            Rate::Audio,
                            UgenOp::OutBus {
                                bus: b_node,
                                channel: ch,
                                input: out_id,
                                mode: BusOutMode::Replace,
                                xfade: None,
                                is_control: false,
                            },
                        );
                    }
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
        // Ndef graphs and inline `{ ... }.play` graphs, allocating private control/audio buses
        // and ordering each source before its consumers.
        let mut allocated_buses: HashMap<(String, bool), (usize, usize)> = HashMap::new();
        let mut bus_channels_needed: BTreeMap<(String, bool), usize> = BTreeMap::new();
        let mut consumer_deps: Vec<(String, String)> = Vec::new();
        let mut inline_deps: Vec<(usize, String)> = Vec::new();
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
            if let Some(graph) = self
                .jit
                .ndefs
                .get(consumer_name)
                .and_then(|e| e.graph.as_ref())
            {
                for node in &graph.nodes {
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
        }
        for (node_id, spec) in &self.inline_persistent {
            for node in &spec.graph.nodes {
                if let UgenOp::Param { name, .. } = &node.op
                    && let Some((is_ctrl, ch, src_name)) = parse_ndef_marker(name)
                {
                    let entry = bus_channels_needed
                        .entry((src_name.clone(), is_ctrl))
                        .or_insert(1);
                    *entry = (*entry).max(ch.saturating_add(1));
                    active_ndefs.insert(src_name.clone());
                    inline_deps.push((*node_id, src_name));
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
                let outs = graph.outputs.clone();
                if let Ok(b_node) = graph.push(Rate::Scalar, UgenOp::Const(bus.index as f64)) {
                    let rate = if is_ctrl { Rate::Control } else { Rate::Audio };
                    for ch in 0..bus.channels {
                        let out_id = outs[ch % outs.len()];
                        let _ = graph.push(
                            rate,
                            UgenOp::OutBus {
                                bus: b_node,
                                channel: ch,
                                input: out_id,
                                mode: BusOutMode::Replace,
                                xfade: None,
                                is_control: is_ctrl,
                            },
                        );
                    }
                    if !was_playing {
                        graph.writes_explicit_bus = true;
                    } else if !graph.writes_explicit_bus && !is_ctrl {
                        // Source was also `.play`ed to speakers. Emit explicit bus 0 output too
                        // so `OutBus` to private bus does not mute speaker output.
                        if let Ok(b0) = graph.push(Rate::Scalar, UgenOp::Const(0.0)) {
                            for (ch, out_id) in outs.iter().copied().take(2).enumerate() {
                                let _ = graph.push(
                                    Rate::Audio,
                                    UgenOp::OutBus {
                                        bus: b0,
                                        channel: ch,
                                        input: out_id,
                                        mode: BusOutMode::Add,
                                        xfade: None,
                                        is_control: false,
                                    },
                                );
                            }
                            graph.writes_explicit_bus = true;
                        }
                    }
                }
            }
        }

        // A node that reads a proxy runs behind it, through chains of any length.
        let node_of = |name: &str| self.server.proxies.get(name).copied();
        let mut reads: Vec<(Option<usize>, Option<usize>)> = Vec::new();
        for (consumer_name, src_name) in &consumer_deps {
            reads.push((node_of(consumer_name), node_of(src_name)));
        }
        for (node, src_name) in &inline_deps {
            reads.push((Some(*node), node_of(src_name)));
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
        for (node, spec) in &mut self.inline_persistent {
            spec.order = orders.get(node).copied().unwrap_or(spec.order);
        }
        for (name, node) in &self.server.proxies {
            if let (Some(entry), Some(order)) = (self.jit.ndefs.get_mut(name), orders.get(node)) {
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
                        channel: ch.min(bus_ch.saturating_sub(1)),
                        is_control: is_ctrl,
                    };
                }
            }
        };

        for consumer_name in &ndef_names {
            if let Some(graph) = self
                .jit
                .ndefs
                .get_mut(consumer_name)
                .and_then(|e| e.graph.as_mut())
            {
                rewrite_graph(graph);
            }
        }
        for (_, spec) in &mut self.inline_persistent {
            rewrite_graph(&mut spec.graph);
        }
    }
}
