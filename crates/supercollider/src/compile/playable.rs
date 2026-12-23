use super::*;

/// A pattern, a routine or an event of the score, which sounds from `play` to `stop`.
pub(super) struct Lane {
    pub(super) source: LaneSource,
    span: Span,
    /// The tempo of the `TempoClock` that `play` got.
    tempo_bps: Option<f64>,
    playing: bool,
}

pub(super) enum LaneSource {
    Ready(Pattern),
    /// A pattern that names a `Pdef`. A later line can still change the `Pdef`, so the
    /// pattern unrolls at finalization.
    Pattern(Arc<EventPattern>),
    /// The events of a routine, or of the `Tdef` with this name.
    Task(Option<String>, Vec<MaterializedEvent>),
}

impl Lane {
    /// True for `Pdef(\name).play`. Other patterns with the name in them play on their own.
    fn is_pdef(&self, name: &str) -> bool {
        matches!(&self.source, LaneSource::Pattern(pattern)
            if matches!(&**pattern, EventPattern::Named(n) if n == name))
    }

    fn is_tdef(&self, name: &str) -> bool {
        matches!(&self.source, LaneSource::Task(Some(n), _) if n == name)
    }
}

/// Methods that change or stop what plays, and give it back.
pub(super) fn is_player_method(method: &str) -> bool {
    matches!(
        method,
        "set"
            | "setn"
            | "xset"
            | "stop"
            | "clear"
            | "end"
            | "pause"
            | "release"
            | "free"
            | "freeAll"
            | "deepFree"
            | "fadeTime_"
            | "quant_"
    )
}

impl ProgramCompiler {
    /// Add a lane, which `start_lane` starts.
    fn push_lane(&mut self, source: LaneSource, span: Span) -> Result<usize, Diagnostic> {
        if self.lanes.len() >= MAX_LANES {
            return Err(lane_limit_err(span));
        }
        self.lanes.push(Lane {
            source,
            span,
            tempo_bps: None,
            playing: false,
        });
        Ok(self.lanes.len() - 1)
    }

    fn start_lane(&mut self, index: usize, tempo_bps: Option<f64>, span: Span) {
        let lane = &mut self.lanes[index];
        lane.playing = true;
        lane.tempo_bps = tempo_bps;
        lane.span = span;
    }

    /// Take the patterns of the lanes that play at the end of the score.
    pub(super) fn playing_lanes(&mut self) -> Result<Vec<Pattern>, Diagnostic> {
        let mut patterns = Vec::new();
        for lane in std::mem::take(&mut self.lanes) {
            let pattern = match lane.source {
                _ if !lane.playing => continue,
                LaneSource::Ready(pattern) => pattern,
                LaneSource::Pattern(pattern) => {
                    if matches!(&*pattern, EventPattern::Named(name) if !self.jit.pdefs.contains_key(name))
                    {
                        continue;
                    }
                    self.pattern_lane(&pattern, lane.span)?
                }
                LaneSource::Task(_, events) if events.is_empty() => continue,
                LaneSource::Task(_, events) => self.routine_lane(events),
            };
            patterns.push(self.at_tempo(pattern, lane.tempo_bps));
            self.push_span(lane.span);
        }
        Ok(patterns)
    }

    /// The lane of a routine, which `play` starts.
    pub(super) fn routine(
        &mut self,
        class: &str,
        body: &[Stmt],
        span: Span,
    ) -> Result<TopVal, Diagnostic> {
        let events = self.unroll_routine_block(body, span)?;
        Ok(TopVal::Lane {
            index: self.push_lane(LaneSource::Task(None, events), span)?,
            name: format!("a {class}"),
        })
    }

    /// `fork { ... }` or `{ ... }.fork`: a routine that plays at once.
    pub(super) fn fork(&mut self, body: &[Stmt], span: Span) -> Result<TopVal, Diagnostic> {
        let routine = self.routine("Routine", body, span)?;
        if let TopVal::Lane { index, .. } = routine {
            self.start_lane(index, None, span);
        }
        Ok(routine)
    }

    /// The lane of `Tdef(\name)`. A task takes the place of the one that it has.
    pub(super) fn tdef(
        &mut self,
        name: String,
        task: Option<Vec<MaterializedEvent>>,
        span: Span,
    ) -> Result<TopVal, Diagnostic> {
        let index = match self.lanes.iter().position(|lane| lane.is_tdef(&name)) {
            Some(index) => index,
            None => self.push_lane(LaneSource::Task(Some(name.clone()), Vec::new()), span)?,
        };
        if let Some(task) = task
            && let LaneSource::Task(_, events) = &mut self.lanes[index].source
        {
            *events = task;
        }
        Ok(TopVal::Lane {
            index,
            name: format!("Tdef('{name}')"),
        })
    }

    /// The value that a method of a player acts on. A variable of a `ProxySpace` is a proxy
    /// there, unless it holds something that plays by itself.
    pub(super) fn eval_player(&mut self, expr: &Expr) -> Result<TopVal, Diagnostic> {
        match &expr.kind {
            ExprKind::EnvVar(name)
                if self.jit.proxy_space_active
                    && !self.env_vars.get(name).is_some_and(TopVal::is_player) =>
            {
                Ok(TopVal::Proxy(name.clone()))
            }
            _ => self.eval_top_value(expr),
        }
    }

    /// What `play` can start: a proxy, a lane, an event or an event pattern.
    fn eval_playable(&mut self, expr: &Expr) -> Result<TopVal, Diagnostic> {
        let is_task = |class: &Expr| {
            matches!(
                ident_name(class),
                Some("Ndef" | "Tdef" | "Routine" | "Task")
            )
        };
        let gives_value = match &expr.kind {
            ExprKind::Group(stmts) if let [Stmt::Expr(inner)] = &stmts[..] => {
                return self.eval_playable(inner);
            }
            ExprKind::Event(_)
            | ExprKind::Ident(_)
            | ExprKind::EnvVar(_)
            | ExprKind::Index { .. } => true,
            ExprKind::Call { callee, .. } => is_task(callee),
            ExprKind::MethodCall {
                receiver, method, ..
            } => {
                is_player_method(method) || method == "play" || method == "new" && is_task(receiver)
            }
            _ => false,
        };
        if gives_value {
            let value = self.eval_player(expr)?;
            if matches!(
                value,
                TopVal::Proxy(_) | TopVal::Lane { .. } | TopVal::Event(_) | TopVal::EventPattern(_)
            ) {
                return Ok(value);
            }
        }
        self.compile_event_pattern(expr, 0)
            .map(TopVal::EventPattern)
    }

    /// Start what `receiver` gives. The value that comes back is what `stop` ends.
    pub(super) fn play(
        &mut self,
        receiver: &Expr,
        args: &[Arg],
        span: Span,
    ) -> Result<TopVal, Diagnostic> {
        // `SystemClock.play(aRoutine)`
        if matches!(
            ident_name(receiver),
            Some("SystemClock" | "AppClock" | "TempoClock")
        ) {
            return match args.first() {
                Some(task) => self.play(&task.value, &[], span),
                None => Ok(TopVal::Nil),
            };
        }
        if let Some(synth) = self.play_synth(receiver, args, span)? {
            return Ok(synth);
        }
        let tempo_bps = args
            .first()
            .and_then(|a| self.extract_tempo_clock_bps(&a.value));
        let player = match self.eval_playable(receiver)? {
            TopVal::EventPattern(pattern) => self.play_pattern(pattern, tempo_bps, span)?,
            TopVal::Event(map) => {
                let events = self.event_map_to_materialized_list(&map);
                let ends = events.iter().map(|e| e.start_beat + e.dur_beats);
                let loop_beats = ends.fold(1.0_f64, f64::max);
                let lane = self.materialized_events_to_pattern(events, loop_beats, 0.0, false);
                let index = self.push_lane(LaneSource::Ready(lane), span)?;
                self.start_lane(index, None, span);
                return Ok(TopVal::Event(map));
            }
            TopVal::Lane { index, name } => {
                self.start_lane(index, tempo_bps, span);
                TopVal::Lane { index, name }
            }
            TopVal::Proxy(name) => {
                self.jit.ensure_ndef(&name, span)?.playing = true;
                self.push_span(span);
                TopVal::Proxy(name)
            }
            other => return Ok(other),
        };
        self.post(format!("-> {}", player.format_post()));
        Ok(player)
    }

    fn play_pattern(
        &mut self,
        pattern: Arc<EventPattern>,
        tempo_bps: Option<f64>,
        span: Span,
    ) -> Result<TopVal, Diagnostic> {
        // A `Pdef` has one player, however often it is played.
        let pdef = match &*pattern {
            EventPattern::Named(name) => self.lanes.iter().position(|lane| lane.is_pdef(name)),
            _ => None,
        };
        let index = match pdef {
            Some(index) => index,
            None => {
                let source = if pattern.uses_names() {
                    LaneSource::Pattern(Arc::clone(&pattern))
                } else {
                    LaneSource::Ready(self.pattern_lane(&pattern, span)?)
                };
                self.push_lane(source, span)?
            }
        };
        self.start_lane(index, tempo_bps, span);
        Ok(if matches!(*pattern, EventPattern::Named(_)) {
            TopVal::EventPattern(pattern)
        } else {
            TopVal::Lane {
                index,
                name: "an EventStreamPlayer".to_owned(),
            }
        })
    }

    /// Run a method that changes or stops what plays.
    pub(super) fn eval_player_method(
        &mut self,
        player: &TopVal,
        method: &str,
        args: &[Arg],
        span: Span,
    ) -> Result<(), Diagnostic> {
        match (method, player) {
            ("set" | "setn" | "xset", TopVal::Proxy(name)) => {
                let updates = self.parse_param_pairs(args)?;
                self.jit.ensure_ndef(name, span)?.set_params(&updates);
            }
            (
                "set" | "setn" | "xset",
                TopVal::Synth { id, .. } | TopVal::Group(GroupHandle { id, .. }),
            ) => {
                let updates = self.parse_param_pairs(args)?;
                self.server.set_synth_params(*id, &updates);
            }
            ("release", TopVal::Synth { id, .. } | TopVal::Group(GroupHandle { id, .. })) => {
                self.server.release_synth(*id);
            }
            (
                "free" | "freeAll" | "deepFree" | "stop" | "clear" | "end" | "pause",
                TopVal::Synth { id, .. } | TopVal::Group(GroupHandle { id, .. }),
            ) => self.server.free_synth(*id),
            ("stop" | "clear" | "end" | "pause", _) => self.stop_player(player, method),
            ("fadeTime_" | "quant_", _) => {
                if let Some(value) = self.eval_arg_num(args, 0) {
                    self.set_player_property(player, method.trim_end_matches('_'), value, span)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// `Ndef(\x).fadeTime = 2` or `Pdef(\x).quant = 4`.
    pub(super) fn set_player_property(
        &mut self,
        player: &TopVal,
        property: &str,
        value: f64,
        span: Span,
    ) -> Result<(), Diagnostic> {
        match (property, player) {
            ("fadeTime", TopVal::Proxy(name)) => {
                self.jit.ensure_ndef(name, span)?.fade_time_secs = value.max(0.0);
            }
            ("quant", TopVal::EventPattern(pattern)) => {
                if let EventPattern::Named(name) = &**pattern {
                    self.insert_pdef_quant(name.clone(), value.max(0.0), span)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// `Ndef(\x).source = { ... }` or `Pdef(\x).source = Pbind(...)`.
    pub(super) fn set_player_source(
        &mut self,
        player: &TopVal,
        source: &Expr,
        value: TopVal,
        span: Span,
    ) -> Result<(), Diagnostic> {
        match player {
            TopVal::Proxy(name) => {
                if let Some(graph) = self.compile_function(source)? {
                    self.set_ndef_graph(name, graph, span)?;
                }
            }
            TopVal::EventPattern(pattern) => {
                if let EventPattern::Named(name) = &**pattern
                    && let Some(source) = self.event_pattern_of(Some(value), 0)?
                {
                    self.insert_pdef(name.clone(), source, span)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn stop_player(&mut self, player: &TopVal, method: &str) {
        let clear = method == "clear";
        match player {
            TopVal::Proxy(name) => {
                if let Some(proxy) = self.jit.ndefs.get_mut(name) {
                    proxy.playing = false;
                    if clear {
                        proxy.graph = None;
                        proxy.filters.clear();
                        proxy.patterns.clear();
                        proxy.routed_out_bus = None;
                        proxy.routed_in_bus = None;
                        proxy.params.clear();
                    }
                }
                if clear && self.jit.proxy_space_active {
                    self.env_vars.remove(name);
                }
            }
            TopVal::EventPattern(pattern) => {
                if let EventPattern::Named(name) = &**pattern {
                    for lane in self.lanes.iter_mut().filter(|lane| lane.is_pdef(name)) {
                        lane.playing = false;
                    }
                    if clear {
                        self.jit.pdefs.remove(name);
                    }
                }
            }
            TopVal::Lane { index, .. } => {
                let lane = &mut self.lanes[*index];
                lane.playing = false;
                if clear && let LaneSource::Task(Some(_), events) = &mut lane.source {
                    events.clear();
                }
            }
            _ => return,
        }
        self.post(format!("-> {} {method}", player.format_post()));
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
            let index = self.push_lane(LaneSource::Pattern(pattern), span)?;
            self.start_lane(index, None, span);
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
            let lane = self.pattern_lane(&pattern, span)?;
            let index = self.push_lane(LaneSource::Ready(lane), span)?;
            self.start_lane(index, None, span);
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
    fn pattern_lane(
        &mut self,
        pattern: &Arc<EventPattern>,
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
        Ok(stack_parts(parts))
    }

    fn routine_lane(&mut self, events: Vec<MaterializedEvent>) -> Pattern {
        let ends = events.iter().map(|e| e.start_beat + e.dur_beats);
        let loop_beats = ends.fold(4.0_f64, f64::max);
        self.materialized_events_to_pattern(events, loop_beats, 0.0, false)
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
                    self.server.newest_def_synth()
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
