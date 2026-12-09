use super::*;

impl ProgramCompiler {
    pub(super) fn eval_top_stmt(&mut self, stmt: &Stmt) -> Result<(), Diagnostic> {
        match stmt {
            Stmt::VarDecl { bindings, .. } => {
                for (name, init) in bindings {
                    let val = match init {
                        Some(expr) => self.eval_top_value(expr)?,
                        None => TopVal::Nil,
                    };
                    self.vars.insert(name.clone(), val);
                }
                Ok(())
            }
            Stmt::Expr(expr) => self.eval_top_expr(expr),
        }
    }

    pub(super) fn eval_top_expr(&mut self, expr: &Expr) -> Result<(), Diagnostic> {
        match &expr.kind {
            ExprKind::Group(stmts) => {
                for s in stmts {
                    self.eval_top_stmt(s)?;
                }
                Ok(())
            }
            ExprKind::Assign { target, value } => self.eval_assign(target, value, expr.span),
            // `Ndef(\a) <>> Ndef(\b)` proxy routing!
            ExprKind::Binary {
                op: BinOp::ProxyChain,
                left,
                right,
            } => {
                if let (Some(src), Some(dst)) =
                    (self.extract_ndef_name(left), self.extract_ndef_name(right))
                {
                    let bus = self.server.alloc_audio_bus(2);
                    self.jit.route_ndef(&src, &dst, bus.index, expr.span)?;
                    self.jit.ensure_ndef(&dst, expr.span)?.playing = true;
                    self.source_spans.push((expr.span.start, expr.span.end));
                }
                Ok(())
            }
            // Standalone `Ndef(\x, { ... })`, `Pdef(\p, ...)`, `Pbindef(\p, ...)`, `Tdef(\t, ...)`
            // or `Synth(\name, [...])` or `MIDIdef.*` / `OSCdef(...)`
            ExprKind::Call { callee, args } => {
                self.eval_top_call(callee, args, expr.span)?;
                Ok(())
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => self.eval_top_method_stmt(receiver, method, args, expr),
            _ => {
                let _ = self.eval_top_value(expr)?;
                Ok(())
            }
        }
    }

    pub(super) fn eval_assign(
        &mut self,
        target: &AssignTarget,
        value: &Expr,
        span: Span,
    ) -> Result<(), Diagnostic> {
        match target {
            AssignTarget::Ident(name) => {
                let val = self.eval_top_value(value)?;
                self.vars.insert(name.clone(), val);
                Ok(())
            }
            AssignTarget::EnvVar(name) => {
                // In `ProxySpace`, assigning a `{ ... }` block to `~name` defines an `Ndef`.
                if self.jit.proxy_space_active
                    && let ExprKind::Block { params, body } = &value.kind
                {
                    let imported = self.export_imported_vars();
                    let graph = compile_ugen_block(
                        params,
                        body,
                        value.span,
                        &imported,
                        &mut self.server,
                        &mut self.rng,
                    )?;
                    self.jit.ensure_ndef(name, span)?.graph = Some(graph);
                    return Ok(());
                }
                let val = self.eval_top_value(value)?;
                if self.jit.proxy_space_active
                    && self.jit.ndefs.get(name).is_some_and(|e| e.playing)
                {
                    match &val {
                        TopVal::EventPattern(spec) => {
                            let lane = self.materialize_spec_to_pattern(spec);
                            self.lanes.push(lane);
                            self.source_spans.push((value.span.start, value.span.end));
                        }
                        TopVal::Expr(pe) => {
                            let _ = self.emit_playable(pe, value.span, None);
                        }
                        _ => {}
                    }
                }
                self.env_vars.insert(name.clone(), val);
                Ok(())
            }
            // `Ndef(\fx)[1] = \filter -> { |in| ... }`, `Ndef(\x)[1] = \set -> Pbind(...)`,
            // `Ndef(\fx)[1] = nil`, or array mutation `arr[i] = val`
            AssignTarget::Index { receiver, index } => {
                if let Some(ndef_name) = self.extract_ndef_name(receiver) {
                    let slot =
                        self.eval_top_value(index)?.as_num().unwrap_or(1.0).max(0.0) as usize;
                    if matches!(value.kind, ExprKind::Nil) {
                        self.jit.ensure_ndef(&ndef_name, span)?.clear_filter(slot);
                        return Ok(());
                    }
                    if let ExprKind::Binary {
                        op: BinOp::Assoc,
                        left,
                        right,
                    } = &value.kind
                        && let ExprKind::Symbol(role) = &left.kind
                    {
                        if (role == "filter" || role == "filterIn")
                            && let ExprKind::Block { params, body } = &right.kind
                        {
                            let imported = self.export_imported_vars();
                            let flt_graph = compile_filter_block(
                                params,
                                body,
                                right.span,
                                &imported,
                                &mut self.server,
                                &mut self.rng,
                            )?;
                            self.jit
                                .ensure_ndef(&ndef_name, span)?
                                .set_filter(slot, flt_graph);
                            return Ok(());
                        }
                        if role == "set" || role == "xset" {
                            // `Ndef(\x)[1] = \set -> Pbind(...)`: schedule a mono pattern
                            // controlling this Ndef's DSP graph, preserving any `\filter` slots.
                            if let Some((graph, ndef_filters)) =
                                self.jit.ndefs.get(&ndef_name).and_then(|e| {
                                    e.graph.clone().map(|g| {
                                        let flts: Vec<SynthGraph> =
                                            e.filters.iter().map(|(_, fg)| fg.clone()).collect();
                                        (g, flts)
                                    })
                                })
                            {
                                let synth_name = format!("__ndef_{ndef_name}");
                                self.synth_defs.insert(
                                    synth_name.clone(),
                                    SynthDef {
                                        name: synth_name.clone(),
                                        controls: Vec::new(),
                                        graph,
                                    },
                                );
                                let mut spec = self.compile_event_pattern(right, 0)?;
                                spec.mono = true;
                                spec.pairs.insert(
                                    0,
                                    (
                                        "instrument".to_owned(),
                                        ValueStream::Const(PatVal::Sym(synth_name.clone())),
                                    ),
                                );
                                let prev_prog_len = self.programs.len();
                                let lane = self.materialize_spec_to_pattern(&spec);
                                if !ndef_filters.is_empty() {
                                    for p in &mut self.programs[prev_prog_len..] {
                                        if p.synth_def
                                            .as_ref()
                                            .is_some_and(|d| d.name == synth_name)
                                        {
                                            p.post_filters = ndef_filters.clone();
                                        }
                                    }
                                }
                                self.lanes.push(lane);
                                self.jit.ensure_ndef(&ndef_name, span)?.playing = false;
                                self.source_spans.push((span.start, span.end));
                            }
                            return Ok(());
                        }
                    }
                    // Plain `Ndef(\x)[0] = { ... }` sets source graph.
                    if let ExprKind::Block { params, body } = &value.kind {
                        let imported = self.export_imported_vars();
                        let g = compile_ugen_block(
                            params,
                            body,
                            value.span,
                            &imported,
                            &mut self.server,
                            &mut self.rng,
                        )?;
                        self.jit.ensure_ndef(&ndef_name, span)?.graph = Some(g);
                        return Ok(());
                    }
                }
                let idx_val = self.eval_top_value(index)?;
                let new_val = self.eval_top_value(value)?;
                match &receiver.kind {
                    ExprKind::Ident(name) => match self.vars.get_mut(name) {
                        Some(TopVal::Array(items)) => {
                            if let Some(idx) = idx_val.as_num().map(|n| n.max(0.0) as usize)
                                && idx < items.len()
                            {
                                items[idx] = new_val;
                            }
                        }
                        Some(TopVal::Event(map)) => {
                            if let Some(key) = match &idx_val {
                                TopVal::Sym(s) | TopVal::Str(s) => Some(s.clone()),
                                _ => None,
                            } {
                                map.insert(key, new_val);
                            }
                        }
                        _ => {}
                    },
                    ExprKind::EnvVar(name) => match self.env_vars.get_mut(name) {
                        Some(TopVal::Array(items)) => {
                            if let Some(idx) = idx_val.as_num().map(|n| n.max(0.0) as usize)
                                && idx < items.len()
                            {
                                items[idx] = new_val;
                            }
                        }
                        Some(TopVal::Event(map)) => {
                            if let Some(key) = match &idx_val {
                                TopVal::Sym(s) | TopVal::Str(s) => Some(s.clone()),
                                _ => None,
                            } {
                                map.insert(key, new_val);
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                }
                Ok(())
            }
            // `Ndef(\x).fadeTime = 2`, `~x.fadeTime = 2`, `Pdef(\x).quant = 4`, `TempoClock.default.tempo = 2`
            AssignTarget::Prop { receiver, prop } => {
                let val = self.eval_top_value(value)?;
                if prop == "fadeTime"
                    && let Some(ndef_name) = self.extract_ndef_name(receiver)
                    && let Some(secs) = val.as_num()
                {
                    self.jit.ensure_ndef(&ndef_name, span)?.fade_time_secs = secs.max(0.0);
                    return Ok(());
                }
                if prop == "quant"
                    && let Some(pdef_name) = self.extract_pdef_name(receiver)
                    && let Some(q) = val.as_num()
                {
                    self.jit.pdef_quants.insert(pdef_name, q.max(0.0));
                    return Ok(());
                }
                if prop == "tempo"
                    && let Some(bps) = val.as_num()
                {
                    self.server.tempo_bps = Some(bps);
                    return Ok(());
                }
                match &receiver.kind {
                    ExprKind::Ident(name) => {
                        if let Some(TopVal::Event(map)) = self.vars.get_mut(name) {
                            map.insert(prop.clone(), val);
                        }
                    }
                    ExprKind::EnvVar(name) => {
                        if let Some(TopVal::Event(map)) = self.env_vars.get_mut(name) {
                            map.insert(prop.clone(), val);
                        }
                    }
                    _ => {}
                }
                Ok(())
            }
        }
    }

    pub(super) fn eval_scale_new(&mut self, args: &[Arg]) -> Result<TopVal, Diagnostic> {
        let degrees = args
            .first()
            .and_then(|a| self.eval_top_value(&a.value).ok())
            .map(|v| match v {
                TopVal::Array(items) => items.into_iter().filter_map(|x| x.as_num()).collect(),
                TopVal::Scale(sc) => sc.degrees,
                _ => Vec::new(),
            })
            .unwrap_or_default();
        let ppo = args
            .get(1)
            .and_then(|a| self.eval_top_value(&a.value).ok())
            .and_then(|v| v.as_num())
            .unwrap_or(12.0);
        let tuning = args
            .get(2)
            .and_then(|a| self.eval_top_value(&a.value).ok())
            .and_then(|v| match v {
                TopVal::Tuning(t) => Some(t),
                TopVal::Sym(name) | TopVal::Str(name) => Some(ScTuning::from_name(&name)),
                _ => None,
            });
        Ok(TopVal::Scale(ScScale::new(degrees, ppo, tuning)))
    }

    pub(super) fn eval_tuning_new(&mut self, args: &[Arg]) -> Result<TopVal, Diagnostic> {
        let semitones = args
            .first()
            .and_then(|a| self.eval_top_value(&a.value).ok())
            .map(|v| match v {
                TopVal::Array(items) => items.into_iter().filter_map(|x| x.as_num()).collect(),
                _ => Vec::new(),
            })
            .unwrap_or_default();
        let oct_ratio = args
            .get(1)
            .and_then(|a| self.eval_top_value(&a.value).ok())
            .and_then(|v| v.as_num())
            .unwrap_or(2.0);
        let name = args
            .get(2)
            .and_then(|a| self.eval_top_value(&a.value).ok())
            .and_then(|v| v.as_str_or_sym().map(str::to_owned))
            .unwrap_or_else(|| "custom".to_owned());
        Ok(TopVal::Tuning(ScTuning::new(semitones, oct_ratio, name)))
    }

    pub(super) fn eval_top_method_stmt(
        &mut self,
        receiver: &Expr,
        method: &str,
        args: &[Arg],
        orig: &Expr,
    ) -> Result<(), Diagnostic> {
        // Server lifecycle stubs: `s.boot`, `s.waitForBoot { ... }`, `s.sync`.
        if matches!(ident_name(receiver), Some("s") | Some("Server")) {
            match method {
                "boot" | "sync" | "quit" | "freeAll" | "meter" | "scope" => {
                    if method == "boot" && !self.boot_posted {
                        self.boot_posted = true;
                        self.post("Booting server 'localhost' (Rustel native DSP)");
                    }
                    return Ok(());
                }
                "waitForBoot" | "bind" | "doWhenBooted" => {
                    if !self.boot_posted {
                        self.boot_posted = true;
                        self.post("Booting server 'localhost' (Rustel native DSP)");
                    }
                    if let Some(block_arg) = args.first()
                        && let ExprKind::Block { body, .. } = &block_arg.value.kind
                    {
                        for s in body {
                            self.eval_top_stmt(s)?;
                        }
                    }
                    return Ok(());
                }
                _ => {}
            }
        }

        // `ProxySpace.push(s)`
        if ident_name(receiver) == Some("ProxySpace") && matches!(method, "push" | "new") {
            self.jit.proxy_space_active = true;
            return Ok(());
        }

        // `Routine.run { ... }` executes its block in top-level scope so SynthDefs and schedulers run.
        if ident_name(receiver) == Some("Routine") && method == "run" {
            if let Some(block_arg) = args.first() {
                self.exec_block_as_stmts(&block_arg.value)?;
            }
            return Ok(());
        }

        // `TempoClock.sched(delta, { ... })` / `SystemClock.sched(delta, { ... })`
        if method == "sched" || method == "schedAbs" {
            let delta = args
                .first()
                .and_then(|a| self.eval_top_value(&a.value).ok())
                .and_then(|v| v.as_num())
                .unwrap_or(0.0)
                .max(0.0);
            if let Some(block_arg) = args.get(1)
                && let ExprKind::Block { body, .. } = &block_arg.value.kind
            {
                let mut cur_beat = delta;
                let mut all_evs = Vec::new();
                for _ in 0..8 {
                    if cur_beat >= 16.0 || all_evs.len() >= MAX_ROUTINE_STEPS {
                        break;
                    }
                    let mut iter_beat = cur_beat;
                    let last_val =
                        self.exec_routine_stmts(body, &mut iter_beat, &mut all_evs, 0, orig.span)?;
                    // If the block returns a positive number, SC reschedules `dt` beats later.
                    let next_dt = last_val.as_num().filter(|dt| dt.is_finite() && *dt >= 0.05);
                    if let Some(dt) = next_dt {
                        cur_beat += dt;
                    } else {
                        break;
                    }
                }
                self.server.scheduled_events.extend(all_evs);
            }
            return Ok(());
        }

        // `MIDIdef.noteOn(\name, { ... })`, `MIDIdef.cc(...)`, `MIDIFunc.noteOn(...)`
        if matches!(ident_name(receiver), Some("MIDIdef") | Some("MIDIFunc")) {
            let is_def = ident_name(receiver) == Some("MIDIdef");
            let kind = match method {
                "noteOn" => MidiDefKind::NoteOn,
                "noteOff" => MidiDefKind::NoteOff,
                "cc" => MidiDefKind::ControlChange,
                "bend" => MidiDefKind::Bend,
                "program" => MidiDefKind::Program,
                "freeAll" => {
                    self.jit.midi_defs.clear();
                    return Ok(());
                }
                _ => return Ok(()),
            };
            let (name, func_idx) = if is_def {
                let n = args
                    .first()
                    .and_then(|a| self.eval_sym_or_str(&a.value))
                    .unwrap_or_else(|| format!("midi_{}", self.jit.midi_defs.len()));
                (n, 1usize)
            } else {
                (format!("midifunc_{}", self.jit.midi_defs.len()), 0usize)
            };
            let (target_synth, target_param) = args
                .get(func_idx)
                .map(|a| infer_callback_target(&a.value))
                .unwrap_or((None, None));
            let cc_num = if kind == MidiDefKind::ControlChange {
                args.get(func_idx + 1)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .map(|n| n.clamp(0.0, 127.0) as u8)
            } else {
                None
            };
            let chan = args
                .get(func_idx + 2)
                .and_then(|a| self.eval_top_value(&a.value).ok())
                .and_then(|v| v.as_num())
                .map(|n| n.clamp(0.0, 15.0) as u8);
            self.jit.midi_defs.push(MidiDefSpec {
                name: name.clone(),
                kind,
                channel: chan,
                cc_num,
                target_synth,
                target_param,
                param_min: 200.0,
                param_max: 8000.0,
            });
            self.post(format!("-> MIDIdef('{name}', {method})"));
            return Ok(());
        }

        // `OSCdef.new(...)`, `OSCFunc.new(...)`
        if matches!(ident_name(receiver), Some("OSCdef") | Some("OSCFunc")) && method == "new" {
            let _ = self.eval_top_call(receiver, args, orig.span)?;
            return Ok(());
        }

        // `MIDIIn.connectAll` (no-op success stub)
        if ident_name(receiver) == Some("MIDIIn") {
            return Ok(());
        }

        match method {
            "postln" | "post" | "postcs" => {
                let val = self.eval_top_value(receiver)?;
                self.post(val.format_post());
                Ok(())
            }
            "postf" => {
                if let Some(fmt) = self.eval_sym_or_str(receiver) {
                    let formatted = self.format_postf(&fmt, args)?;
                    self.post(formatted);
                }
                Ok(())
            }
            "add" | "store" | "load" => {
                if let Some(def) = self.try_compile_synthdef(receiver)? {
                    self.post(format!("-> a SynthDef('{}')", def.name));
                    self.register_synth_def(def);
                } else if method == "add"
                    && let Some(val_arg) = args.first()
                {
                    let v = self.eval_top_value(&val_arg.value)?;
                    let v_weight = top_val_weight(&v);
                    match &receiver.kind {
                        ExprKind::Ident(n) => {
                            if let Some(TopVal::Array(arr)) = self.vars.get_mut(n) {
                                let cur_weight = arr
                                    .iter()
                                    .fold(1usize, |acc, it| acc.saturating_add(top_val_weight(it)));
                                Self::ensure_weight(
                                    cur_weight.saturating_add(v_weight),
                                    1,
                                    orig.span,
                                )?;
                                arr.push(v);
                            }
                        }
                        ExprKind::EnvVar(n) => {
                            if let Some(TopVal::Array(arr)) = self.env_vars.get_mut(n) {
                                let cur_weight = arr
                                    .iter()
                                    .fold(1usize, |acc, it| acc.saturating_add(top_val_weight(it)));
                                Self::ensure_weight(
                                    cur_weight.saturating_add(v_weight),
                                    1,
                                    orig.span,
                                )?;
                                arr.push(v);
                            }
                        }
                        _ => {}
                    }
                }
                Ok(())
            }
            "play" | "start" => {
                if matches!(
                    ident_name(receiver),
                    Some("SystemClock" | "AppClock" | "TempoClock")
                ) {
                    if let Some(target) = args.first() {
                        return self.emit_playable(&target.value, orig.span, None);
                    }
                    return Ok(());
                }
                let tempo_bps = args
                    .first()
                    .and_then(|a| self.extract_tempo_clock_bps(&a.value));
                self.emit_playable(receiver, orig.span, tempo_bps)
            }
            "stop" | "clear" | "end" | "pause" => {
                if let Some(ndef_name) = self.extract_ndef_name(receiver) {
                    if let Some(entry) = self.jit.ndefs.get_mut(&ndef_name) {
                        entry.playing = false;
                        if method == "clear" {
                            entry.graph = None;
                            entry.filters.clear();
                        }
                    }
                    self.post(format!("-> Ndef('{ndef_name}') {method}"));
                    return Ok(());
                }
                if let Some(pdef_name) = self.extract_pdef_name(receiver) {
                    self.deferred_pdef_plays.retain(|e| e.name != pdef_name);
                    if method == "clear" {
                        self.jit.pdefs.remove(&pdef_name);
                        self.pdef_composites.remove(&pdef_name);
                    }
                    self.post(format!("-> Pdef('{pdef_name}') {method}"));
                    return Ok(());
                }
                if let Some(id) = self.extract_node_id(receiver) {
                    self.server.free_synth(id);
                    return Ok(());
                }
                Ok(())
            }
            "fork" => {
                if let ExprKind::Block { body, .. } = &receiver.kind {
                    let events = self.unroll_routine_block(body, orig.span)?;
                    if !events.is_empty() {
                        let loop_beats = events
                            .iter()
                            .map(|e| e.start_beat + e.dur_beats)
                            .fold(4.0_f64, f64::max);
                        let lane =
                            self.materialized_events_to_pattern(events, loop_beats, 0.0, false);
                        self.lanes.push(lane);
                        self.source_spans.push((orig.span.start, orig.span.end));
                    }
                }
                Ok(())
            }
            // Imperative `~synth.set(\freq, 330)` / `Ndef(\x).set(\freq, 330)` / `.xset`
            "set" | "xset" => {
                if let Some(id) = self.extract_node_id(receiver) {
                    let updates = self.parse_param_pairs(args)?;
                    self.server.set_synth_params(id, &updates);
                } else if let Some(ndef_name) = self.extract_ndef_name(receiver) {
                    let updates = self.parse_param_pairs(args)?;
                    self.jit
                        .ensure_ndef(&ndef_name, orig.span)?
                        .set_params(&updates);
                }
                Ok(())
            }
            "do" => {
                let recv = self.eval_top_value(receiver)?;
                if let Some(cb) = args.first() {
                    match recv {
                        TopVal::Num(n) => {
                            let count = n.clamp(0.0, 256.0) as usize;
                            for i in 0..count {
                                self.bump_step(orig.span)?;
                                self.exec_top_callback(&cb.value, TopVal::Num(i as f64), i)?;
                            }
                        }
                        TopVal::Array(items) => {
                            for (i, item) in items.into_iter().enumerate() {
                                self.bump_step(orig.span)?;
                                self.exec_top_callback(&cb.value, item, i)?;
                            }
                        }
                        _ => {}
                    }
                }
                Ok(())
            }
            "if" => {
                let cond = self.eval_top_value(receiver)?.as_bool();
                let branch = if cond { args.first() } else { args.get(1) };
                if let Some(b) = branch {
                    self.exec_block_as_stmts(&b.value)?;
                }
                Ok(())
            }
            "release" => {
                if let Some(id) = self.extract_node_id(receiver) {
                    self.server.release_synth(id);
                }
                Ok(())
            }
            "free" => {
                if let Some(id) = self.extract_node_id(receiver) {
                    self.server.free_synth(id);
                }
                Ok(())
            }
            "put" => {
                if let (Some(idx_arg), Some(val_arg)) = (args.first(), args.get(1)) {
                    let idx_val = self.eval_top_value(&idx_arg.value)?;
                    let key_opt = self.eval_sym_or_str(&idx_arg.value);
                    let v = self.eval_top_value(&val_arg.value)?;
                    let slot = match &receiver.kind {
                        ExprKind::Ident(n) => self.vars.get_mut(n),
                        ExprKind::EnvVar(n) => self.env_vars.get_mut(n),
                        _ => None,
                    };
                    if let Some(target) = slot {
                        match target {
                            TopVal::Array(arr) => {
                                if let Some(i) = idx_val.as_num() {
                                    let idx = i.max(0.0) as usize;
                                    if idx < arr.len() {
                                        arr[idx] = v;
                                    }
                                }
                            }
                            TopVal::Event(map) => {
                                if let Some(k) = key_opt {
                                    map.insert(k, v);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Ok(())
            }
            "putAll" => {
                if let Some(a0) = args.first()
                    && let TopVal::Event(other) = self.eval_top_value(&a0.value)?
                {
                    let slot = match &receiver.kind {
                        ExprKind::Ident(n) => self.vars.get_mut(n),
                        ExprKind::EnvVar(n) => self.env_vars.get_mut(n),
                        _ => None,
                    };
                    if let Some(TopVal::Event(map)) = slot {
                        map.extend(other);
                    }
                }
                Ok(())
            }
            "removeAt" => {
                if let Some(k_arg) = args.first() {
                    let key_opt = self.eval_sym_or_str(&k_arg.value);
                    let idx_opt = self
                        .eval_top_value(&k_arg.value)
                        .ok()
                        .and_then(|v| v.as_num());
                    let slot = match &receiver.kind {
                        ExprKind::Ident(n) => self.vars.get_mut(n),
                        ExprKind::EnvVar(n) => self.env_vars.get_mut(n),
                        _ => None,
                    };
                    if let Some(target) = slot {
                        match target {
                            TopVal::Event(map) => {
                                if let Some(k) = key_opt {
                                    map.remove(&k);
                                }
                            }
                            TopVal::Array(arr) => {
                                if let Some(i) = idx_opt {
                                    let idx = i.max(0.0) as usize;
                                    if idx < arr.len() {
                                        arr.remove(idx);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Ok(())
            }
            // `~addr.sendMsg('/test', 1, 2)` -> OSC event, or `s.sendMsg("/s_new", "synth", ...)`
            "sendMsg" => {
                let recv = self.eval_top_value(receiver)?;
                let cmd = args
                    .first()
                    .and_then(|a| self.eval_sym_or_str(&a.value))
                    .unwrap_or_default();
                if let TopVal::NetAddr(addr) = recv {
                    let path = if cmd.is_empty() {
                        "/rustel".to_owned()
                    } else {
                        cmd
                    };
                    let mut ev = MaterializedEvent {
                        event_type: "osc".to_owned(),
                        dur_beats: 1.0,
                        osc_host: Some(addr.host),
                        osc_port: Some(addr.port),
                        osc_path: Some(path),
                        ..MaterializedEvent::default()
                    };
                    for (i, arg) in args.iter().skip(1).enumerate() {
                        if let Some(n) = self.eval_top_value(&arg.value)?.as_num() {
                            ev.extra_params.push((format!("arg{i}"), n));
                        }
                    }
                    self.server.scheduled_events.push(ev);
                    self.source_spans.push((orig.span.start, orig.span.end));
                } else if (cmd == "/s_new" || cmd == "s_new")
                    && let Some(synth_name) =
                        args.get(1).and_then(|a| self.eval_sym_or_str(&a.value))
                    && let Some(def) = self.synth_defs.get(&synth_name).cloned()
                {
                    let action_num = args
                        .get(3)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(0.0)
                        .round() as i32;
                    let action = match action_num {
                        1 => AddAction::AddToTail,
                        2 => AddAction::AddBefore,
                        3 => AddAction::AddAfter,
                        _ => AddAction::AddToHead,
                    };
                    let mut params = Vec::new();
                    let mut i = 5;
                    while i + 1 < args.len() {
                        if let Some(k) = self.eval_sym_or_str(&args[i].value)
                            && let Some(v) = self
                                .eval_top_value(&args[i + 1].value)
                                .ok()
                                .and_then(|tv| tv.as_num())
                        {
                            params.push((k, v));
                        }
                        i += 2;
                    }
                    self.server
                        .create_synth(def.name, def.graph, params, None, action);
                    self.source_spans.push((orig.span.start, orig.span.end));
                }
                Ok(())
            }
            // `~midiOut.noteOn(chan, note, vel)`
            "noteOn" => {
                let recv = self.eval_top_value(receiver)?;
                if let TopVal::MidiOut(mout) = recv {
                    let ch = args
                        .first()
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(mout.channel as f64)
                        .clamp(0.0, 15.0) as u8;
                    let note = args
                        .get(1)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(60.0);
                    let vel = args
                        .get(2)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(100.0)
                        / 127.0;
                    let ev = MaterializedEvent {
                        event_type: "midi".to_owned(),
                        midi_note: note,
                        freq_hz: 440.0 * libm::pow(2.0, (note - 69.0) / 12.0),
                        amp: vel.clamp(0.0, 1.0),
                        dur_beats: 0.5,
                        midi_chan: Some(f64::from(ch)),
                        ..MaterializedEvent::default()
                    };
                    self.server.scheduled_events.push(ev);
                    self.source_spans.push((orig.span.start, orig.span.end));
                }
                Ok(())
            }
            "fadeTime_" => {
                if let Some(ndef_name) = self.extract_ndef_name(receiver)
                    && let Some(secs) = args
                        .first()
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                {
                    self.jit.ensure_ndef(&ndef_name, orig.span)?.fade_time_secs = secs.max(0.0);
                }
                Ok(())
            }
            "quant_" => {
                if let Some(pdef_name) = self.extract_pdef_name(receiver)
                    && let Some(q) = args
                        .first()
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                {
                    self.jit.pdef_quants.insert(pdef_name, q.max(0.0));
                }
                Ok(())
            }
            _ => {
                let _ = self.eval_top_value(orig)?;
                Ok(())
            }
        }
    }
}
