//! SuperCollider (`sclang`) program compiler producing native [`ScProgramSpec`]
//! DSP engines, [`rustel_core::Pattern`] event streams, [`BufferRequest`]s, and
//! MIDI/OSC bridge registrations.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rustel_core::{OrderedMap, Pattern, Value};

use crate::ast::{
    Arg, AssignTarget, BinOp, CompClause, Expr, ExprKind, Param, Program, Stmt, UnaryOp,
};
use crate::dsp::{PersistentNodeSpec, ScProgramSpec};
use crate::jitlib::{JitState, MidiDefKind, MidiDefSpec, MidiOutHandle, NetAddrHandle, OscDefSpec};
use crate::lexer::{Diagnostic, Span};
use crate::pattern::{
    EventPatternSpec, MaterializedEvent, PatFn, PatRng, PatVal, StreamBinOp, UnaryStreamOp,
    ValueStream, events_to_rustel_pattern_with_finite, fraction_from_f64,
    materialize_event_pattern_ex,
};
use crate::server::{
    AddAction, BufferRequest, BusHandle, GroupHandle, MAX_PERSISTENT_NODES, NodeState, ScScale,
    ScTuning, ServerState, clump, flop, lace, mirror, pyramid, scramble,
};
use crate::ugen::{BusOutMode, Rate, SynthDef, SynthGraph, UgenOp};
use crate::ugen_compile::{
    DetRng, ImportedVal, compile_filter_block, compile_synthdef_block, compile_ugen_block,
    ident_name,
};

/// Cap on recursive playable-expression resolution (`a = a; a.play`, `Pdef` chains).
const MAX_PLAYABLE_DEPTH: usize = 32;
/// Cap on cumulative array/list elements built during compile-time evaluation.
pub(crate) const MAX_EVAL_VALUES: usize = 8_192;
/// Cap on total compile-time evaluation steps (guards nested `Array.fill`/loops).
const MAX_EVAL_STEPS: usize = 50_000;
/// Cap on recursive closure/callback call depth (prevents native stack overflow).
const MAX_CALL_DEPTH: usize = 24;
/// Cap on routine / `fork` loop iterations unrolled per score.
const MAX_ROUTINE_STEPS: usize = 256;
/// Cap on lines emitted into the SuperCollider Post Window per compilation.
const MAX_POST_LINES: usize = 256;

/// Deferred `Pdef(\name).play` invocation resolved at finalization.
struct DeferredPdefPlay {
    name: String,
    span: Span,
    tempo_bps: Option<f64>,
}

/// Complete output of compiling a `.scd` source document.
#[derive(Clone)]
pub struct CompiledProgram {
    pub synth_defs: Vec<SynthDef>,
    /// Native DSP programs indexed by `sc_synth` preset ID emitted on haps.
    pub programs: Vec<ScProgramSpec>,
    /// Human-readable synth/proxy names matching each `programs` entry (for Post Window display).
    pub program_names: Vec<String>,
    /// External/local buffer load requests referenced by `Buffer.read`/`alloc`/`LocalBuf`.
    pub buffer_requests: Vec<BufferRequest>,
    /// Registered `MIDIdef` / `MIDIFunc` bridge descriptors.
    pub midi_defs: Vec<MidiDefSpec>,
    /// Registered `OSCdef` / `OSCFunc` bridge descriptors.
    pub osc_defs: Vec<OscDefSpec>,
    /// Post Window lines captured from `.postln` / `.post` / `.postf` and server/interpreter status.
    pub post_lines: Vec<String>,
    /// Native Rustel `Pattern` that drives all SuperCollider voices, MIDI, and OSC lanes.
    pub pattern: Pattern,
    /// Whether the program scheduled at least one playable audio, MIDI, or OSC lane.
    pub has_pattern: bool,
    /// Optional score tempo in cycles per second (`TempoClock.default.tempo`).
    pub cps: Option<f64>,
    /// Source byte ranges of playable items for Studio highlight feedback.
    pub source_spans: Vec<(usize, usize)>,
}

impl std::fmt::Debug for CompiledProgram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledProgram")
            .field("synth_defs", &self.synth_defs.len())
            .field("programs", &self.programs.len())
            .field("buffer_requests", &self.buffer_requests.len())
            .field("midi_defs", &self.midi_defs.len())
            .field("osc_defs", &self.osc_defs.len())
            .field("post_lines", &self.post_lines.len())
            .field("has_pattern", &self.has_pattern)
            .field("cps", &self.cps)
            .finish()
    }
}

/// Parse and compile a SuperCollider program into native DSP specs and a `Pattern`.
pub fn compile(source: &str) -> Result<CompiledProgram, Diagnostic> {
    let program = crate::parser::parse(source)?;
    compile_program(&program)
}

/// Join multiple inline SuperCollider source snippets into one `.scd` document,
/// ensuring each non-empty snippet ends with `;`.
pub fn join_inline_sources(sources: &[String]) -> String {
    let mut joined = String::new();
    for src in sources {
        let trimmed = src.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !joined.is_empty() {
            joined.push('\n');
        }
        joined.push_str(trimmed);
        if !trimmed.ends_with(';') {
            joined.push(';');
        }
    }
    joined
}

/// Compile inline SuperCollider definitions (such as `SynthDef(\name, ...).add;`)
/// embedded in a Strudel score, ensuring every declared `SynthDef` is registered
/// as a named `ScProgramSpec` ready for `.s("name")` or `.scsynth("name")`.
pub fn compile_inline_synthdefs(source: &str) -> Result<CompiledProgram, Diagnostic> {
    let program = crate::parser::parse(source)?;
    let mut compiler = ProgramCompiler::new();
    for stmt in &program.statements {
        compiler.eval_top_stmt(stmt)?;
    }
    let defined: Vec<String> = compiler
        .synth_def_list
        .iter()
        .map(|d| d.name.clone())
        .collect();
    for name in defined {
        let _ = compiler.register_instrument_program(&name, false, false);
    }
    compiler.finalize()
}

pub fn compile_program(program: &Program) -> Result<CompiledProgram, Diagnostic> {
    let mut compiler = ProgramCompiler::new();
    for stmt in &program.statements {
        compiler.eval_top_stmt(stmt)?;
    }
    compiler.finalize()
}

mod call;
mod eval;
mod event_pattern;
mod methods;
mod pfunc;
mod playable;
mod routine;
mod routing;
mod stmt;
mod synth;
mod value;
mod value_stream;

use routine::infer_callback_target;
use value::{
    TopVal, const_pat_fn, eval_top_binary, top_val_eq, top_val_to_pat_val, top_val_weight,
};

struct ProgramCompiler {
    synth_defs: HashMap<String, SynthDef>,
    synth_def_list: Vec<SynthDef>,
    vars: HashMap<String, TopVal>,
    env_vars: HashMap<String, TopVal>,
    server: ServerState,
    jit: JitState,
    /// Persistent inline `{ ... }.play` graphs.
    inline_persistent: Vec<PersistentNodeSpec>,
    /// `Pdef(\name).play` calls made before `Pdef(\name, ...)` was defined.
    deferred_pdef_plays: Vec<DeferredPdefPlay>,
    /// Composite `Pdef` bodies (`Ppar`, `Ptpar`, `Pspawner`) compiled directly to `Pattern`.
    pdef_composites: HashMap<String, Pattern>,
    /// Named value pattern proxies (`Pdefn(\key, stream)`).
    pdefns: HashMap<String, ValueStream>,
    /// Compiled `ScProgramSpec`s (indexed by `sc_synth` preset ID).
    programs: Vec<ScProgramSpec>,
    /// SynthDef / proxy names aligned with `programs`.
    program_names: Vec<String>,
    /// Cache `(synth_name, mono, external_amp) -> preset_id`.
    program_cache: HashMap<(String, bool, bool), usize>,
    /// Explicit audio output buses targeted by polyphonic events for each `preset_id`.
    program_out_buses: HashMap<usize, HashSet<usize>>,
    lanes: Vec<Pattern>,
    source_spans: Vec<(usize, usize)>,
    post_lines: Vec<String>,
    boot_posted: bool,
    eval_steps: usize,
    call_depth: usize,
    pfunc_locals: HashMap<String, PatFn>,
    rng: DetRng,
    pat_rng: PatRng,
}

impl ProgramCompiler {
    fn new() -> Self {
        Self {
            synth_defs: HashMap::new(),
            synth_def_list: Vec::new(),
            vars: HashMap::new(),
            env_vars: HashMap::new(),
            server: ServerState::default(),
            jit: JitState::default(),
            inline_persistent: Vec::new(),
            deferred_pdef_plays: Vec::new(),
            pdef_composites: HashMap::new(),
            pdefns: HashMap::new(),
            programs: Vec::new(),
            program_names: Vec::new(),
            program_cache: HashMap::new(),
            program_out_buses: HashMap::new(),
            lanes: Vec::new(),
            source_spans: Vec::new(),
            post_lines: Vec::new(),
            boot_posted: false,
            eval_steps: 0,
            call_depth: 0,
            pfunc_locals: HashMap::new(),
            rng: DetRng::new(),
            pat_rng: PatRng::new(0x5C01_CAFE_BABE_1234),
        }
    }

    /// Store a compiled `SynthDef` and drop stale cached programs for its name.
    fn register_synth_def(&mut self, def: SynthDef) {
        self.program_cache
            .retain(|(name, _, _), _| name != &def.name);
        self.synth_defs.insert(def.name.clone(), def.clone());
        self.synth_def_list.push(def);
    }

    fn ensure_weight(per_item: usize, count: usize, span: Span) -> Result<(), Diagnostic> {
        if per_item.saturating_mul(count) > MAX_EVAL_VALUES {
            return Err(Diagnostic {
                message: "supercollider: expression value limit exceeded".to_owned(),
                offset: Some(span.start),
            });
        }
        Ok(())
    }

    fn post(&mut self, line: impl Into<String>) {
        if self.post_lines.len() >= MAX_POST_LINES {
            return;
        }
        let text = line.into();
        for part in text.lines() {
            if self.post_lines.len() >= MAX_POST_LINES {
                break;
            }
            self.post_lines.push(part.to_owned());
        }
    }

    fn format_postf(&mut self, fmt: &str, args: &[Arg]) -> Result<String, Diagnostic> {
        let mut vals = Vec::with_capacity(args.len());
        for arg in args {
            vals.push(self.eval_top_value(&arg.value)?.format_post());
        }
        let mut out = String::with_capacity(fmt.len() + 16);
        let mut idx = 0usize;
        let mut chars = fmt.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '%' {
                if chars.peek() == Some(&'%') {
                    chars.next();
                    out.push('%');
                } else if let Some(val) = vals.get(idx) {
                    out.push_str(val);
                    idx += 1;
                }
            } else {
                out.push(ch);
            }
        }
        Ok(out)
    }

    fn bump_step(&mut self, span: Span) -> Result<(), Diagnostic> {
        self.eval_steps = self.eval_steps.saturating_add(1);
        if self.eval_steps > MAX_EVAL_STEPS {
            return Err(Diagnostic {
                message: "supercollider: compile-time evaluation step limit exceeded".to_owned(),
                offset: Some(span.start),
            });
        }
        Ok(())
    }

    fn export_imported_vars(&self) -> HashMap<String, ImportedVal> {
        let mut memo = HashMap::new();
        let mut out = HashMap::with_capacity(self.vars.len() + self.env_vars.len());
        for (k, v) in &self.vars {
            if let Some(iv) = v.to_imported_memo(&mut memo) {
                out.insert(k.clone(), iv);
            }
        }
        for (k, v) in &self.env_vars {
            if let Some(iv) = v.to_imported_memo(&mut memo) {
                out.insert(format!("~{k}"), iv.clone());
                out.entry(k.clone()).or_insert(iv);
            }
        }
        out
    }

    fn default_synth_def(&self) -> SynthDef {
        // SuperCollider's classic default synth: warm detuned saw/sine with ASR envelope.
        let mut g = SynthGraph::new();
        let freq = g.push(Rate::Control, UgenOp::Freq).unwrap_or(0);
        let amp = g
            .push(
                Rate::Control,
                UgenOp::Param {
                    name: "amp".to_owned(),
                    default: 0.25,
                },
            )
            .unwrap_or(0);
        let gate = g.push(Rate::Control, UgenOp::Gate).unwrap_or(0);
        let saw = g.push(Rate::Audio, UgenOp::Saw { freq }).unwrap_or(0);
        let cutoff = g.push(Rate::Scalar, UgenOp::Const(2200.0)).unwrap_or(0);
        let filt = g
            .push(
                Rate::Audio,
                UgenOp::Lpf {
                    input: saw,
                    freq: cutoff,
                },
            )
            .unwrap_or(0);
        let env = g
            .push(
                Rate::Control,
                UgenOp::EnvGen {
                    shape: Box::new(crate::ugen::EnvShape::Asr {
                        attack: 0.01,
                        sustain: 1.0,
                        release: 0.15,
                        curve: crate::ugen::EnvCurve::Numeric(-4.0),
                    }),
                    gate: Some(gate),
                    time_scale: None,
                    done_action: 2,
                },
            )
            .unwrap_or(0);
        let scaled = g.push(Rate::Audio, UgenOp::Mul(filt, env)).unwrap_or(0);
        let out = g.push(Rate::Audio, UgenOp::Mul(scaled, amp)).unwrap_or(0);
        let bus0 = g.push(Rate::Scalar, UgenOp::Const(0.0)).unwrap_or(0);
        let _ = g.push(
            Rate::Audio,
            UgenOp::OutBus {
                bus: bus0,
                channel: 0,
                input: out,
                mode: BusOutMode::Add,
                xfade: None,
                is_control: false,
            },
        );
        let _ = g.push(
            Rate::Audio,
            UgenOp::OutBus {
                bus: bus0,
                channel: 1,
                input: out,
                mode: BusOutMode::Add,
                xfade: None,
                is_control: false,
            },
        );
        g.writes_explicit_bus = true;
        SynthDef {
            name: "default".to_owned(),
            controls: vec![
                ("freq".to_owned(), 440.0),
                ("amp".to_owned(), 0.25),
                ("gate".to_owned(), 1.0),
            ],
            graph: g,
        }
    }

    fn register_instrument_program(
        &mut self,
        synth_name: &str,
        mono: bool,
        external_amp: bool,
    ) -> (usize, Vec<String>) {
        let key = (synth_name.to_owned(), mono, external_amp);
        if let Some(&preset_id) = self.program_cache.get(&key) {
            let params = self.programs[preset_id]
                .synth_def
                .as_ref()
                .map(|d| d.graph.param_names().into_iter().map(|(k, _)| k).collect())
                .unwrap_or_default();
            return (preset_id, params);
        }
        let def = self
            .synth_defs
            .get(synth_name)
            .cloned()
            .unwrap_or_else(|| self.default_synth_def());
        let param_names: Vec<String> = def
            .graph
            .param_names()
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        let preset_id = self.programs.len();
        self.program_names.push(synth_name.to_owned());
        self.programs.push(ScProgramSpec {
            synth_def: Some(def),
            post_filters: Vec::new(),
            persistent_nodes: Vec::new(),
            buffers: Arc::from([]),
            mono,
            external_amp,
        });
        self.program_cache.insert(key, preset_id);
        (preset_id, param_names)
    }

    fn finalize(mut self) -> Result<CompiledProgram, Diagnostic> {
        // Resolve any `Pdef(\name).play` calls that appeared before `Pdef(\name, ...)`.
        let deferred = std::mem::take(&mut self.deferred_pdef_plays);
        for DeferredPdefPlay {
            name,
            span,
            tempo_bps,
        } in deferred
        {
            let resolved_lane = if let Some(spec) = self.jit.pdefs.get(&name).cloned() {
                Some(self.materialize_spec_to_pattern(&spec))
            } else {
                self.pdef_composites.get(&name).cloned()
            };
            if let Some(mut lane) = resolved_lane {
                if let Some(bps) = tempo_bps
                    && bps > 0.0
                {
                    let base_bps = self.server.tempo_bps.unwrap_or(1.0).max(0.05);
                    let scale = (bps / base_bps).clamp(0.1, 8.0);
                    if (scale - 1.0).abs() > 1e-4 {
                        lane = lane.fast(fraction_from_f64(scale));
                    }
                }
                self.lanes.push(lane);
                self.source_spans.push((span.start, span.end));
            }
        }

        // Apply Ndef `<>>` routing before collecting persistent nodes.
        self.apply_ndef_routing();

        // Materialize local buffers (Alloc/Collection/SineTable/fallback Read) once and share via Arc.
        let shared_buffers: Arc<[crate::dsp::ScBuffer]> = Arc::from(
            self.server
                .buffer_requests
                .iter()
                .map(|req| req.materialize_local(48_000.0))
                .collect::<Vec<_>>(),
        );

        // Collect all persistent nodes: inline `{ ... }.play`, imperative `Synth(...)`, and playing `Ndef`s.
        let mut persistent_nodes = Vec::new();
        persistent_nodes.extend(std::mem::take(&mut self.inline_persistent));
        persistent_nodes.extend(self.server.active_persistent_nodes());
        persistent_nodes.extend(self.jit.playing_ndef_nodes());

        // Route persistent FX nodes (`In.ar` / `InFeedback.ar`) only to polyphonic programs that
        // write to the same audio bus, keeping standalone `Ndef` chains and bus-0 sources
        // in their own dedicated persistent engine.
        let resolve_bus_id = |graph: &crate::ugen::SynthGraph,
                              params: &[(String, f64)],
                              node_idx: usize|
         -> Option<usize> {
            match graph.nodes.get(node_idx).map(|n| &n.op) {
                Some(UgenOp::Const(v)) if v.is_finite() && *v >= 0.0 => Some(v.round() as usize),
                Some(UgenOp::Param { name, default }) => {
                    let val = params
                        .iter()
                        .rev()
                        .find(|(k, _)| k == name)
                        .map(|(_, v)| *v)
                        .unwrap_or(*default);
                    (val.is_finite() && val >= 0.0).then_some(val.round() as usize)
                }
                _ => None,
            }
        };

        let mut node_in_buses: Vec<Option<std::collections::HashSet<usize>>> =
            Vec::with_capacity(persistent_nodes.len());
        let mut node_out_buses: Vec<std::collections::HashSet<usize>> =
            Vec::with_capacity(persistent_nodes.len());
        let mut is_fx_node: Vec<bool> = Vec::with_capacity(persistent_nodes.len());
        let mut standalone_src_out_buses: std::collections::HashSet<usize> =
            std::collections::HashSet::new();

        for node in &persistent_nodes {
            let mut in_set = std::collections::HashSet::new();
            let mut any_in = false;
            let mut unknown_in = false;
            let mut out_set = std::collections::HashSet::new();
            for n in &node.graph.nodes {
                match &n.op {
                    UgenOp::In {
                        bus,
                        is_control: false,
                        ..
                    }
                    | UgenOp::InFeedback { bus, .. } => {
                        any_in = true;
                        match resolve_bus_id(&node.graph, &node.params, *bus) {
                            Some(b) => {
                                in_set.insert(b);
                            }
                            None => {
                                unknown_in = true;
                            }
                        }
                    }
                    UgenOp::OutBus {
                        bus,
                        is_control: false,
                        ..
                    } => {
                        if let Some(b) = resolve_bus_id(&node.graph, &node.params, *bus) {
                            out_set.insert(b);
                        }
                    }
                    _ => {}
                }
            }
            if !any_in {
                standalone_src_out_buses.extend(out_set.iter().copied());
            }
            is_fx_node.push(any_in);
            node_in_buses.push(if unknown_in { None } else { Some(in_set) });
            node_out_buses.push(out_set);
        }

        let mut attached_preset_ids: Vec<usize> = Vec::new();
        let mut consumed_fx: Vec<bool> = vec![false; persistent_nodes.len()];
        let any_fx_node = is_fx_node.iter().any(|&v| v);

        if any_fx_node && !self.programs.is_empty() {
            for (preset_id, prog) in self.programs.iter_mut().enumerate() {
                let Some(def) = &prog.synth_def else {
                    continue;
                };
                let mut prog_buses = self
                    .program_out_buses
                    .get(&preset_id)
                    .cloned()
                    .unwrap_or_default();
                let mut prog_unknown_bus = false;
                if prog_buses.is_empty() {
                    let mut saw_out = false;
                    for n in &def.graph.nodes {
                        if let UgenOp::OutBus {
                            bus,
                            is_control: false,
                            ..
                        } = &n.op
                        {
                            saw_out = true;
                            match resolve_bus_id(&def.graph, &[], *bus) {
                                Some(b) => {
                                    prog_buses.insert(b);
                                }
                                None => {
                                    prog_unknown_bus = true;
                                }
                            }
                        }
                    }
                    if !saw_out && !def.graph.outputs.is_empty() {
                        prog_buses.insert(0);
                    }
                }

                // Transitively gather persistent FX nodes reading any bus written by `prog`.
                let mut active_buses = prog_buses;
                let mut matched_indices: Vec<usize> = Vec::new();
                let mut changed = true;
                while changed {
                    changed = false;
                    for idx in 0..persistent_nodes.len() {
                        if !is_fx_node[idx] || matched_indices.contains(&idx) {
                            continue;
                        }
                        let reads_match = match &node_in_buses[idx] {
                            None => prog_unknown_bus || !active_buses.is_empty(),
                            Some(in_set) => {
                                prog_unknown_bus || in_set.iter().any(|b| active_buses.contains(b))
                            }
                        };
                        if reads_match {
                            matched_indices.push(idx);
                            active_buses.extend(node_out_buses[idx].iter().copied());
                            changed = true;
                        }
                    }
                }

                if !matched_indices.is_empty() {
                    matched_indices.sort_unstable();
                    for idx in matched_indices {
                        prog.persistent_nodes.push(persistent_nodes[idx].clone());
                        // Mark consumed as poly-only FX if no standalone persistent source
                        // writes to its input buses.
                        let fed_by_standalone = match &node_in_buses[idx] {
                            Some(in_set) => {
                                in_set.iter().any(|b| standalone_src_out_buses.contains(b))
                            }
                            None => !standalone_src_out_buses.is_empty(),
                        };
                        if !fed_by_standalone {
                            consumed_fx[idx] = true;
                        }
                    }
                    attached_preset_ids.push(preset_id);
                }
            }
        }

        // Share local buffers across all instrument programs with zero deep-cloning.
        for prog in &mut self.programs {
            prog.buffers = Arc::clone(&shared_buffers);
        }

        // Keep attached persistent FX engines alive from frame 0 so `SuperColliderInsert`
        // renders reverb and delay tails between pattern notes without spamming Post Window.
        for preset_id in attached_preset_ids {
            let mut map = OrderedMap::new();
            map.insert("sc_synth".to_owned(), Value::F64(preset_id as f64));
            map.insert("_sc_persistent".to_owned(), Value::F64(1.0));
            map.insert("_sc_fx_keepalive".to_owned(), Value::F64(1.0));
            map.insert("gain".to_owned(), Value::F64(1.0));
            self.lanes
                .push(rustel_core::pure(Value::Object(map)).fast(fraction_from_f64(32.0)));
        }

        // Emit a dedicated continuous lane for all remaining standalone persistent nodes
        // (e.g. `Ndef(\src) <>> Ndef(\filt)`, `{ ... }.play`, standalone drones/granular layers).
        let remaining_persistent: Vec<PersistentNodeSpec> = persistent_nodes
            .into_iter()
            .enumerate()
            .filter_map(|(idx, node)| (!consumed_fx[idx]).then_some(node))
            .collect();
        if !remaining_persistent.is_empty() {
            let preset_id = self.programs.len();
            let label = remaining_persistent
                .iter()
                .filter_map(|n| n.name.as_deref())
                .next()
                .unwrap_or("synth")
                .to_owned();
            self.program_names.push(label);
            self.programs.push(ScProgramSpec {
                synth_def: None,
                post_filters: Vec::new(),
                persistent_nodes: remaining_persistent,
                buffers: shared_buffers,
                mono: false,
                external_amp: false,
            });
            let mut map = OrderedMap::new();
            map.insert("sc_synth".to_owned(), Value::F64(preset_id as f64));
            map.insert("_sc_persistent".to_owned(), Value::F64(1.0));
            map.insert("gain".to_owned(), Value::F64(1.0));
            // Ping 32x per cycle (~62.5 ms at 120 BPM) with exact slot duration so live `Ndef`
            // edits crossfade cleanly with zero dropout and `.stop`/`.clear` releases quickly.
            self.lanes
                .push(rustel_core::pure(Value::Object(map)).fast(fraction_from_f64(32.0)));
        }

        // Convert any top-level `TempoClock.sched` / `NetAddr.sendMsg` / `MIDIOut` events.
        if !self.server.scheduled_events.is_empty() {
            let events = std::mem::take(&mut self.server.scheduled_events);
            let loop_beats = events
                .iter()
                .map(|e| e.start_beat + e.dur_beats)
                .fold(4.0_f64, f64::max);
            let lane = self.materialized_events_to_pattern(events, loop_beats, 0.0, false);
            self.lanes.push(lane);
        }

        let has_pattern = !self.lanes.is_empty();
        let pattern = match self.lanes.len() {
            0 => rustel_core::silence(),
            1 => self.lanes.remove(0),
            _ => rustel_core::stack(self.lanes),
        };

        // TempoClock.default.tempo is beats/sec; Rustel cps = beats/sec / 4.0 (4 beats/cycle).
        let cps = self
            .server
            .tempo_bps
            .filter(|t| t.is_finite() && *t > 0.0)
            .map(|bps| (bps / 4.0).clamp(0.05, 8.0));

        Ok(CompiledProgram {
            synth_defs: self.synth_def_list,
            programs: self.programs,
            program_names: self.program_names,
            buffer_requests: self.server.buffer_requests,
            midi_defs: self.jit.midi_defs,
            osc_defs: self.jit.osc_defs,
            post_lines: self.post_lines,
            pattern,
            has_pattern,
            cps,
            source_spans: self.source_spans,
        })
    }
}
