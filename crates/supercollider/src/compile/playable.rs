use super::*;

impl ProgramCompiler {
    pub(super) fn emit_playable(
        &mut self,
        receiver: &Expr,
        span: Span,
        tempo_bps: Option<f64>,
    ) -> Result<(), Diagnostic> {
        // `{ ... }.play` -> native persistent DspGraph node!
        if let ExprKind::Block { params, body } = &receiver.kind {
            if self.inline_persistent.len() >= MAX_PERSISTENT_NODES {
                return Ok(());
            }
            let imported = self.export_imported_vars();
            let graph = compile_ugen_block(
                params,
                body,
                receiver.span,
                &imported,
                &mut self.server,
                &mut self.rng,
            )?;
            let order = 10_000_i32.saturating_add(self.inline_persistent.len() as i32);
            let temp_name = format!("temp__{}", self.inline_persistent.len());
            self.post(format!("-> Synth('{temp_name}')"));
            self.inline_persistent.push(PersistentNodeSpec {
                name: Some(temp_name),
                graph,
                previous_graph: None,
                filters: Vec::new(),
                params: Vec::new(),
                gain: 1.0,
                fade_time_secs: 0.0,
                order,
            });
            self.push_span(span);
            return Ok(());
        }

        // `Ndef(\name, { ... }).play` or `Ndef(\name).play` or `~proxy.play` in ProxySpace
        if let Some(ndef_name) = self.extract_ndef_name(receiver) {
            if let ExprKind::Call { args, .. } = &receiver.kind
                && let Some(block_arg) = args.get(1)
                && let ExprKind::Block { params, body } = &block_arg.value.kind
            {
                let imported = self.export_imported_vars();
                let graph = compile_ugen_block(
                    params,
                    body,
                    block_arg.value.span,
                    &imported,
                    &mut self.server,
                    &mut self.rng,
                )?;
                self.jit.ensure_ndef(&ndef_name, span)?.graph = Some(graph);
            }
            self.jit.ensure_ndef(&ndef_name, span)?.playing = true;
            self.post(format!("-> Ndef('{ndef_name}')"));
            self.push_span(span);
            return Ok(());
        }

        // `(freq: 440, dur: 0.5, amp: 0.2).play` or chord `(degree: [0, 2, 4], scale: Scale.dorian).play`
        if let ExprKind::Event(_) = &receiver.kind
            && let TopVal::Event(map) = self.eval_top_value(receiver)?
        {
            let evs = self.event_map_to_materialized_list(&map);
            let loop_beats = evs
                .iter()
                .map(|e| e.start_beat + e.dur_beats)
                .fold(1.0_f64, f64::max);
            let lane = self.materialized_events_to_pattern(evs, loop_beats, 0.0, false);
            self.push_lane(lane, span)?;
            self.push_span(span);
            return Ok(());
        }

        // `SynthDef(\name, { ... }).play` shorthand
        if let ExprKind::Call { callee, args } = &receiver.kind
            && ident_name(callee) == Some("SynthDef")
        {
            if let Some(def) = self.compile_synthdef_args(args, receiver.span)? {
                self.post(format!("-> a SynthDef('{}')", def.name));
                self.register_synth_def(def.clone(), receiver.span)?;
                self.server.create_synth(
                    def.name,
                    def.graph,
                    Vec::new(),
                    None,
                    AddAction::AddToHead,
                );
                self.push_span(span);
            }
            return Ok(());
        }

        // `Tdef(\name, { ... }).play` / `Routine({ ... }).play` / `Task({ ... }).play`
        if let ExprKind::Call { callee, args } = &receiver.kind
            && matches!(
                ident_name(callee),
                Some("Routine") | Some("Task") | Some("Tdef")
            )
        {
            let val = self.eval_top_call(callee, args, receiver.span)?;
            if let Some(name) = self.tdef_name(receiver)
                && (args.len() == 1 || matches!(val, TopVal::RoutineEvents(_)))
            {
                self.post(format!("-> Tdef('{name}')"));
                self.playing_tdefs.insert(name, (span, tempo_bps));
                return Ok(());
            }
            if let TopVal::RoutineEvents(evs) = val {
                if !evs.is_empty() {
                    let lane = self.routine_lane(evs, tempo_bps);
                    self.push_lane(lane, span)?;
                    self.push_span(span);
                }
                return Ok(());
            }
        }

        // Every other pattern, or a variable that holds a `Routine`.
        let held = match &receiver.kind {
            ExprKind::Ident(name) => self.vars.get(name),
            ExprKind::EnvVar(name) => self.env_vars.get(name),
            _ => None,
        };
        if let Some(TopVal::RoutineEvents(events)) = held {
            let events = events.clone();
            let lane = self.routine_lane(events, tempo_bps);
            self.push_lane(lane, span)?;
            self.post("-> an EventStreamPlayer");
            self.push_span(span);
            return Ok(());
        }
        let pattern = self.compile_event_pattern(receiver, 0)?;
        self.play_pattern(pattern, tempo_bps, span)
    }

    pub(super) fn tdef_name(&self, expr: &Expr) -> Option<String> {
        match &expr.kind {
            ExprKind::Call { callee, args } if ident_name(callee) == Some("Tdef") => {
                self.eval_sym_or_str(&args.first()?.value)
            }
            _ => None,
        }
    }

    fn play_pattern(
        &mut self,
        pattern: Arc<EventPattern>,
        tempo_bps: Option<f64>,
        span: Span,
    ) -> Result<(), Diagnostic> {
        let name = match &*pattern {
            EventPattern::Named(name) => Some(name.clone()),
            _ => None,
        };
        if pattern.uses_names() {
            let play = DeferredPlay {
                pattern,
                span,
                tempo_bps,
            };
            // A `Pdef` has one player, however often it is played.
            let old = name
                .as_ref()
                .and_then(|name| self.deferred_plays.iter_mut().find(|p| p.is_pdef(name)));
            if let Some(old) = old {
                *old = play;
            } else if self.deferred_plays.len() < MAX_LANES {
                self.deferred_plays.push(play);
            } else {
                return Err(lane_limit_err(span));
            }
        } else {
            let lane = self.pattern_lane(&pattern, tempo_bps, span)?;
            self.push_lane(lane, span)?;
            self.push_span(span);
        }
        self.post(match name {
            Some(name) => format!("-> Pdef('{name}')"),
            None => "-> an EventStreamPlayer".to_owned(),
        });
        Ok(())
    }

    /// Play the patterns of the proxies. Each proxy plays what the score gave it last.
    pub(super) fn play_proxies(&mut self) -> Result<(), Diagnostic> {
        let playing = self.jit.ndefs.values().filter(|proxy| proxy.playing);
        let mut playing: Vec<_> = playing
            .map(|proxy| (proxy.order, proxy.name.clone()))
            .collect();
        playing.sort();
        for (_, name) in playing {
            let proxy = &self.jit.ndefs[&name];
            if proxy.graph.is_none() {
                self.play_proxy_source(&name, proxy.span)?;
            } else if !proxy.patterns.is_empty() {
                self.play_set_slots(&name, proxy.span)?;
            }
        }
        Ok(())
    }

    /// Play the pattern or the other proxy that a variable of a `ProxySpace` holds.
    fn play_proxy_source(&mut self, proxy: &str, span: Span) -> Result<(), Diagnostic> {
        if !self.jit.proxy_space_active {
            return Ok(());
        }
        let source = self.env_vars.get(proxy).cloned();
        if let Ok(Some(pattern)) = self.event_pattern_of(source.clone(), 0) {
            self.deferred_plays.push(DeferredPlay {
                pattern,
                span,
                tempo_bps: None,
            });
        } else if let Some(TopVal::Expr(other)) = source
            && let Some(other) = self.extract_ndef_name(&other)
        {
            self.jit.ensure_ndef(&other, span)?.playing = true;
        }
        Ok(())
    }

    /// Play the patterns in the `\set` slots of a proxy. In place of its node, a synth with
    /// its graph and its filters plays each pattern.
    fn play_set_slots(&mut self, proxy: &str, span: Span) -> Result<(), Diagnostic> {
        let entry = self.jit.ensure_ndef(proxy, span)?;
        let Some(graph) = entry.graph.clone() else {
            return Ok(());
        };
        entry.playing = false;
        let filters: Vec<_> = entry
            .filters
            .iter()
            .map(|(_, graph)| graph.clone())
            .collect();
        let patterns = entry.patterns.clone();
        // With the `::` it cannot be the name of a `SynthDef(\ident, ...)`.
        let synth = format!("::ndef::{proxy}");
        let def = SynthDef {
            name: synth.clone(),
            controls: Vec::new(),
            graph,
        };
        self.synth_defs.insert(synth.clone(), def);
        for (_, over) in patterns {
            let instrument = ValueStream::Const(PatVal::Sym(synth.clone()));
            let base = Arc::new(EventPattern::Bind(EventPatternSpec {
                pairs: vec![("instrument".to_owned(), instrument)],
                mono: true,
                articulate: false,
            }));
            let pattern = Arc::new(EventPattern::Chain { over, base });
            let lane = self.pattern_lane(&pattern, None, span)?;
            self.push_lane(lane, span)?;
        }
        for program in &mut self.programs {
            if program
                .synth_def
                .as_ref()
                .is_some_and(|def| def.name == synth)
            {
                program.post_filters = filters.clone();
            }
        }
        Ok(())
    }

    /// The lane that plays an event pattern. Its names play what their `Pdef` holds now.
    pub(super) fn pattern_lane(
        &mut self,
        pattern: &Arc<EventPattern>,
        tempo_bps: Option<f64>,
        span: Span,
    ) -> Result<Pattern, Diagnostic> {
        let lanes =
            unroll(pattern, &self.jit, &mut self.pat_rng).ok_or_else(|| layer_limit_err(span))?;
        let mut parts = Vec::with_capacity(lanes.len());
        let mut voice = None;
        for lane in lanes {
            // A mono program has one voice, so each `Pmono` needs a program of its own.
            if lane.voice.is_some() && lane.voice != voice {
                voice = lane.voice;
                self.program_cache.retain(|(_, mono, _), _| !mono);
            }
            parts.push(self.materialized_events_to_pattern_with_finite(
                lane.notes,
                lane.beats,
                lane.start_beat,
                false,
                !lane.loops,
            ));
        }
        Ok(self.at_tempo(stack_parts(parts), tempo_bps))
    }

    pub(super) fn routine_lane(
        &mut self,
        events: Vec<MaterializedEvent>,
        tempo_bps: Option<f64>,
    ) -> Pattern {
        let ends = events.iter().map(|e| e.start_beat + e.dur_beats);
        let loop_beats = ends.fold(4.0_f64, f64::max);
        let lane = self.materialized_events_to_pattern(events, loop_beats, 0.0, false);
        self.at_tempo(lane, tempo_bps)
    }

    /// Play a lane on a `TempoClock` of its own.
    fn at_tempo(&self, lane: Pattern, tempo_bps: Option<f64>) -> Pattern {
        let Some(bps) = tempo_bps.filter(|bps| bps.is_finite() && *bps > 0.0) else {
            return lane;
        };
        let base_bps = self
            .server
            .tempo_bps
            .filter(|t| t.is_finite())
            .unwrap_or(1.0)
            .max(0.05);
        let scale = (bps / base_bps).clamp(0.1, 8.0);
        if (scale - 1.0).abs() > 1e-4 {
            lane.fast(fraction_from_f64(scale))
        } else {
            lane
        }
    }

    pub(super) fn materialized_events_to_pattern(
        &mut self,
        events: Vec<MaterializedEvent>,
        loop_beats: f64,
        beat_offset: f64,
        mono: bool,
    ) -> Pattern {
        self.materialized_events_to_pattern_with_finite(
            events,
            loop_beats,
            beat_offset,
            mono,
            false,
        )
    }

    pub(super) fn materialized_events_to_pattern_with_finite(
        &mut self,
        mut events: Vec<MaterializedEvent>,
        loop_beats: f64,
        beat_offset: f64,
        mono: bool,
        finite: bool,
    ) -> Pattern {
        let remaining =
            MAX_TOTAL_MATERIALIZED_EVENTS.saturating_sub(self.total_materialized_events);
        if remaining == 0 {
            return rustel_core::silence();
        }
        if events.len() > remaining {
            events.truncate(remaining);
        }
        self.total_materialized_events =
            self.total_materialized_events.saturating_add(events.len());
        type SetGroupEntry = (String, Vec<(String, f64)>, Vec<MaterializedEvent>);
        let mut by_instrument: BTreeMap<(String, bool), Vec<MaterializedEvent>> = BTreeMap::new();
        let instrument = |ev: &MaterializedEvent| (ev.instrument.clone(), ev.mono || mono);
        let mut set_groups: HashMap<usize, SetGroupEntry> = HashMap::new();
        let mut passthrough = Vec::new();
        for mut ev in events {
            if ev.event_type == "midi" || ev.event_type == "osc" {
                passthrough.push(ev);
            } else if ev.event_type == "set" {
                let req_id_entry = ev
                    .extra_params
                    .iter()
                    .find(|(k, _)| k == "id")
                    .map(|(_, v)| *v);
                let target_id = if let Some(raw_id) = req_id_entry {
                    if raw_id.is_finite() && raw_id >= 0.0 {
                        let id = raw_id.round() as usize;
                        self.server.synths.contains_key(&id).then_some(id)
                    } else {
                        None
                    }
                } else {
                    self.server.synths.keys().max().copied()
                };
                if let Some(node_id) = target_id
                    && let Some(synth) = self.server.synths.get_mut(&node_id)
                {
                    synth.state = NodeState::Freed;
                    let synth_name = synth.synth_name.clone();
                    let init_params = synth.params.clone();
                    ev.instrument = synth_name.clone();
                    ev.retrigger = false;
                    set_groups
                        .entry(node_id)
                        .or_insert_with(|| (synth_name, init_params, Vec::new()))
                        .2
                        .push(ev);
                } else if req_id_entry.is_none() {
                    by_instrument.entry(instrument(&ev)).or_default().push(ev);
                }
            } else {
                by_instrument.entry(instrument(&ev)).or_default().push(ev);
            }
        }
        let mut parts = Vec::new();
        let mut set_ids: Vec<usize> = set_groups.keys().copied().collect();
        set_ids.sort();
        for node_id in set_ids {
            if let Some((inst, init_params, mut group)) = set_groups.remove(&node_id) {
                for ev in &mut group {
                    for (k, v) in &init_params {
                        if k == "freq" || k == "amp" || k == "pan" {
                            continue;
                        }
                        if !ev.extra_params.iter().any(|(ek, _)| ek == k) {
                            ev.extra_params.push((k.clone(), *v));
                        }
                    }
                    if !ev.explicit_pitch
                        && let Some((_, init_freq)) = init_params.iter().find(|(k, _)| k == "freq")
                        && init_freq.is_finite()
                        && *init_freq > 0.0
                    {
                        ev.freq_hz = init_freq.clamp(1.0, 24_000.0);
                        ev.midi_note = crate::units::cps_midi(ev.freq_hz);
                    }
                    if !ev.explicit_amp
                        && let Some((_, init_amp)) = init_params.iter().find(|(k, _)| k == "amp")
                        && init_amp.is_finite()
                    {
                        ev.amp = *init_amp;
                        ev.explicit_amp = true;
                    }
                }
                let has_explicit_amp = group.iter().any(|e| e.explicit_amp);
                let Some((preset_id, param_names)) =
                    self.register_instrument_program(&inst, true, has_explicit_amp)
                else {
                    continue;
                };
                let pat = events_to_rustel_pattern_with_finite(
                    &group,
                    loop_beats,
                    beat_offset,
                    finite,
                    |ev| Some(build_synth_hap_controls(ev, preset_id, &param_names)),
                );
                parts.push(pat);
            }
        }
        for ((inst, mono), group) in by_instrument {
            let has_explicit_amp = group.iter().any(|e| e.explicit_amp);
            let Some((preset_id, param_names)) =
                self.register_instrument_program(&inst, mono, has_explicit_amp)
            else {
                continue;
            };
            for ev in &group {
                for (k, v) in &ev.extra_params {
                    if (k == "out" || k == "outBus" || k == "bus") && v.is_finite() && *v >= 0.0 {
                        self.program_out_buses
                            .entry(preset_id)
                            .or_default()
                            .insert(v.round() as usize);
                    }
                }
            }
            let pat = events_to_rustel_pattern_with_finite(
                &group,
                loop_beats,
                beat_offset,
                finite,
                |ev| Some(build_synth_hap_controls(ev, preset_id, &param_names)),
            );
            parts.push(pat);
        }
        if !passthrough.is_empty() {
            parts.push(events_to_rustel_pattern_with_finite(
                &passthrough,
                loop_beats,
                beat_offset,
                finite,
                |ev| Some(build_bridge_hap_controls(ev)),
            ));
        }
        stack_parts(parts)
    }
}

fn stack_parts(mut parts: Vec<Pattern>) -> Pattern {
    match parts.len() {
        0 => rustel_core::silence(),
        1 => parts.remove(0),
        _ => rustel_core::stack(parts),
    }
}

fn finite_or(v: f64, fallback: f64) -> f64 {
    if v.is_finite() { v } else { fallback }
}

fn is_reserved_bridge_key(k: &str) -> bool {
    k.starts_with('^')
        || matches!(
            k,
            "osc"
                | "oscport"
                | "oschost"
                | "oscpath"
                | "busport"
                | "superdirt"
                | "sc_synth"
                | "scsynth"
                | "csound"
                | "vst"
                | "vsti"
                | "midi"
                | "midiport"
                | "serialport"
        )
}

pub(super) fn build_synth_hap_controls(
    ev: &MaterializedEvent,
    preset_id: usize,
    param_names: &[String],
) -> OrderedMap {
    let mut map = OrderedMap::new();
    map.insert("sc_synth".to_owned(), Value::F64(preset_id as f64));
    map.insert("note".to_owned(), Value::F64(finite_or(ev.midi_note, 60.0)));
    map.insert(
        "freq".to_owned(),
        Value::F64(finite_or(ev.freq_hz, 440.0).clamp(1.0, 24_000.0)),
    );
    map.insert(
        "gain".to_owned(),
        Value::F64(finite_or(ev.amp, 0.5).clamp(0.0, 4.0)),
    );
    if let Some(pan) = ev.pan.filter(|p| p.is_finite()) {
        // Avoid double-panning when the SynthDef already declares its own `pan`
        // control (e.g. `Pan2.ar(sig, pan)`): route native `-1..1` pan solely via
        // `_sc_p_<idx>` and carry `_sc_pan` for Post Window display.
        map.insert("_sc_pan".to_owned(), Value::F64(pan.clamp(-1.0, 1.0)));
        if !param_names.iter().any(|p| p == "pan") {
            // SuperCollider pan is -1..1; Rustel orbit pan is 0..1.
            map.insert(
                "pan".to_owned(),
                Value::F64(((pan + 1.0) * 0.5).clamp(0.0, 1.0)),
            );
        }
    }
    if let Some(legato) = ev.legato.filter(|l| l.is_finite()) {
        map.insert("legato".to_owned(), Value::F64(legato.clamp(0.005, 16.0)));
    }
    if !ev.retrigger {
        map.insert("_sc_retrig".to_owned(), Value::F64(0.0));
    }
    for (k, v) in &ev.extra_params {
        if v.is_finite()
            && let Some(idx) = param_names.iter().position(|p| p == k)
        {
            map.insert(format!("_sc_p_{idx}"), Value::F64(*v));
        }
    }
    map
}

pub(super) fn build_bridge_hap_controls(ev: &MaterializedEvent) -> OrderedMap {
    let mut map = OrderedMap::new();
    if ev.event_type == "midi" {
        map.insert(
            "midiport".to_owned(),
            Value::Str(
                ev.midi_port
                    .clone()
                    .unwrap_or_else(|| "default".to_owned())
                    .into(),
            ),
        );
        map.insert("note".to_owned(), Value::F64(finite_or(ev.midi_note, 60.0)));
        map.insert(
            "velocity".to_owned(),
            Value::F64(finite_or(ev.amp, 0.5).clamp(0.0, 1.0)),
        );
        if let Some(ch) = ev.midi_chan.filter(|c| c.is_finite()) {
            map.insert("midichan".to_owned(), Value::F64(ch.clamp(0.0, 15.0) + 1.0));
        }
    } else if ev.event_type == "osc" {
        map.insert("osc".to_owned(), Value::F64(1.0));
        if let Some(host) = &ev.osc_host {
            map.insert("oschost".to_owned(), Value::Str(host.clone().into()));
        }
        if let Some(port) = ev.osc_port {
            map.insert("oscport".to_owned(), Value::F64(f64::from(port)));
        }
        // Runtime's OSC bridge routes strictly to `/dirt/play` and ignores custom paths,
        // and user extra parameters must never overwrite routing keys.
        for (k, v) in &ev.extra_params {
            if v.is_finite() && !is_reserved_bridge_key(k) {
                map.insert(k.clone(), Value::F64(*v));
            }
        }
    }
    map
}
