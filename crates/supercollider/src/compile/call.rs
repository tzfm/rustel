use super::*;
use crate::ugen_compile::find_arg;

impl ProgramCompiler {
    pub(super) fn eval_top_call(
        &mut self,
        callee: &Expr,
        args: &[Arg],
        call: &Expr,
    ) -> Result<TopVal, Diagnostic> {
        let Some(name) = ident_name(callee) else {
            return Ok(TopVal::Nil);
        };
        let span = call.span;
        match name {
            "SynthDef" => {
                if let Some(def) = self.compile_synthdef_args(args, span)? {
                    self.post(format!("-> a SynthDef('{}')", def.name));
                    self.register_synth_def(def, span)?;
                }
                Ok(TopVal::Nil)
            }
            "Synth" => self.eval_synth_ctor("new", args, span),
            "Scale" => self.eval_scale_new(args),
            "Tuning" => self.eval_tuning_new(args),
            "Group" => Ok(self.eval_group_ctor("new", args)),
            "Ndef" => {
                let Some(name) = find_arg(args, 0, "key").and_then(|e| self.eval_sym_or_str(e))
                else {
                    return Ok(TopVal::Nil);
                };
                if let Some(object) = find_arg(args, 1, "object")
                    && let Some(graph) = self.compile_function(object)?
                {
                    self.set_ndef_graph(&name, graph, span)?;
                }
                Ok(TopVal::Proxy(name))
            }
            "Pdefn" => {
                if let Some(name) = find_arg(args, 0, "key").and_then(|e| self.eval_sym_or_str(e))
                    && let Some(item) = find_arg(args, 1, "item")
                {
                    let stream = self.compile_value_stream(item, 0)?;
                    self.insert_pdefn(name.clone(), stream, span)?;
                    self.post(format!("-> Pdefn('{name}')"));
                }
                Ok(TopVal::Nil)
            }
            "Tdef" => {
                let Some(name) = find_arg(args, 0, "key").and_then(|e| self.eval_sym_or_str(e))
                else {
                    return Ok(TopVal::Nil);
                };
                let task = match find_arg(args, 1, "item").map(|e| &e.kind) {
                    Some(ExprKind::Block { body, .. }) => {
                        Some(self.unroll_routine_block(body, span)?)
                    }
                    _ => None,
                };
                self.tdef(name, task, span)
            }
            "Routine" | "Task" | "fork" => {
                let body = match args.first().map(|a| &a.value.kind) {
                    Some(ExprKind::Block { body, .. }) => &body[..],
                    _ => &[],
                };
                if name == "fork" {
                    self.fork(body, span)
                } else {
                    self.routine(name, body, span)
                }
            }
            "play" => match args.first() {
                Some(target) => self.play(&target.value, &[], span),
                None => Ok(TopVal::Nil),
            },
            "NetAddr" => {
                let host = find_arg(args, 0, "hostname")
                    .and_then(|e| self.eval_sym_or_str(e))
                    .unwrap_or_else(|| "127.0.0.1".to_owned());
                let port = self
                    .named_arg_num(args, 1, "port")
                    .unwrap_or(57120.0)
                    .clamp(1.0, 65535.0) as u16;
                Ok(TopVal::NetAddr(NetAddrHandle { host, port }))
            }
            "MIDIOut" => Ok(self.midi_out(args)),
            "Dictionary" | "IdentityDictionary" | "Event" => Ok(TopVal::Event(HashMap::new())),
            "List" | "Array" | "Set" | "IdentitySet" | "Order" => Ok(TopVal::Array(Vec::new())),
            "ProxySpace" => {
                self.jit.proxy_space_active = true;
                Ok(TopVal::Nil)
            }
            "Rest" => Ok(TopVal::Rest(self.rest_beats(args))),
            "OSCdef" => {
                let def_name = find_arg(args, 0, "key")
                    .and_then(|e| self.eval_sym_or_str(e))
                    .unwrap_or_else(|| "osc".to_owned());
                let path = find_arg(args, 2, "path")
                    .and_then(|e| self.eval_sym_or_str(e))
                    .unwrap_or_else(|| "/rustel".to_owned());
                let (target_synth, target_param) = find_arg(args, 1, "func")
                    .map(infer_callback_target)
                    .unwrap_or((None, None));
                if let Some(existing) = self.jit.osc_defs.iter_mut().find(|d| d.name == def_name) {
                    *existing = OscDefSpec {
                        name: def_name.clone(),
                        path: path.clone(),
                        port: None,
                        target_synth,
                        target_param,
                    };
                } else if self.jit.osc_defs.len() < MAX_BRIDGE_DEFS {
                    self.jit.osc_defs.push(OscDefSpec {
                        name: def_name.clone(),
                        path: path.clone(),
                        port: None,
                        target_synth,
                        target_param,
                    });
                }
                self.post(format!("-> OSCdef('{def_name}', '{path}')"));
                Ok(TopVal::Nil)
            }
            "OSCFunc" => {
                let (target_synth, target_param) = find_arg(args, 0, "func")
                    .map(infer_callback_target)
                    .unwrap_or((None, None));
                let path = find_arg(args, 1, "path")
                    .and_then(|e| self.eval_sym_or_str(e))
                    .unwrap_or_else(|| "/rustel".to_owned());
                if self.jit.osc_defs.len() < MAX_BRIDGE_DEFS {
                    self.jit.osc_defs.push(OscDefSpec {
                        name: format!("oscfunc_{}", self.jit.osc_defs.len()),
                        path,
                        port: None,
                        target_synth,
                        target_param,
                    });
                }
                Ok(TopVal::Nil)
            }
            "postln" | "post" => {
                if let Some(arg) = args.first() {
                    let val = self.eval_top_value(&arg.value)?;
                    if !self.post_full() {
                        self.post(val.format_post());
                    }
                    return Ok(val);
                }
                Ok(TopVal::Nil)
            }
            "postf" => {
                if let Some(fmt_arg) = args.first()
                    && let Some(fmt) = self.eval_sym_or_str(&fmt_arg.value)
                {
                    if self.post_full() {
                        for a in &args[1..] {
                            let _ = self.eval_top_value(&a.value)?;
                        }
                    } else {
                        let formatted = self.format_postf(&fmt, &args[1..], span)?;
                        self.post(formatted);
                    }
                }
                Ok(TopVal::Nil)
            }
            "if" => {
                let cond = args
                    .first()
                    .map(|a| self.eval_top_value(&a.value))
                    .transpose()?
                    .is_some_and(|v| v.as_bool());
                let branch = if cond { args.get(1) } else { args.get(2) };
                if let Some(b) = branch {
                    self.eval_block_or_value(&b.value)
                } else {
                    Ok(TopVal::Nil)
                }
            }
            "switch" => {
                let target = args
                    .first()
                    .map(|a| self.eval_top_value(&a.value))
                    .transpose()?
                    .unwrap_or(TopVal::Nil);
                let mut i = 1;
                while i + 1 < args.len() {
                    let key = self.eval_top_value(&args[i].value)?;
                    if top_val_eq(&target, &key) {
                        return self.eval_block_or_value(&args[i + 1].value);
                    }
                    i += 2;
                }
                if i < args.len() {
                    return self.eval_block_or_value(&args[i].value);
                }
                Ok(TopVal::Nil)
            }
            "case" => {
                let mut i = 0;
                while i + 1 < args.len() {
                    let cond = self.eval_block_or_value(&args[i].value)?.as_bool();
                    if cond {
                        return self.eval_block_or_value(&args[i + 1].value);
                    }
                    i += 2;
                }
                if i < args.len() {
                    return self.eval_block_or_value(&args[i].value);
                }
                Ok(TopVal::Nil)
            }
            "while" => {
                let Some(cond_arg) = args.first() else {
                    return Ok(TopVal::Nil);
                };
                let body_arg = args.get(1);
                let mut last = TopVal::Nil;
                for _ in 0..512 {
                    self.bump_step(span)?;
                    if !self.eval_block_or_value(&cond_arg.value)?.as_bool() {
                        break;
                    }
                    if let Some(b) = body_arg {
                        last = self.eval_block_or_value(&b.value)?;
                    }
                }
                Ok(last)
            }
            "for" | "forBy" => {
                let start = self.eval_arg_num(args, 0).unwrap_or(0.0);
                let end = self.eval_arg_num(args, 1).unwrap_or(0.0);
                let (step, fn_idx) = if name == "forBy" {
                    let st = self.eval_arg_num(args, 2).unwrap_or(1.0);
                    (st, 3)
                } else {
                    (if end >= start { 1.0 } else { -1.0 }, 2)
                };
                if step == 0.0 {
                    return Ok(TopVal::Nil);
                }
                let Some(body_arg) = args.get(fn_idx) else {
                    return Ok(TopVal::Nil);
                };
                let mut cur = start;
                let mut iter = 0usize;
                let mut last = TopVal::Nil;
                while iter < 512 && ((step > 0.0 && cur <= end) || (step < 0.0 && cur >= end)) {
                    self.bump_step(span)?;
                    if let ExprKind::Block { params, body } = &body_arg.value.kind {
                        let saved_p0 = params.first().map(|p| {
                            (
                                p.name.clone(),
                                self.vars.insert(p.name.clone(), TopVal::Num(cur)),
                            )
                        });
                        let saved_p1 = params.get(1).map(|p| {
                            (
                                p.name.clone(),
                                self.vars.insert(p.name.clone(), TopVal::Num(iter as f64)),
                            )
                        });
                        let res = self.eval_block_stmts_in_scope(body);
                        for saved in [saved_p1, saved_p0].into_iter().flatten() {
                            match saved.1 {
                                Some(prev) => {
                                    self.vars.insert(saved.0, prev);
                                }
                                None => {
                                    self.vars.remove(&saved.0);
                                }
                            }
                        }
                        last = res?;
                    } else {
                        last = self.eval_block_or_value(&body_arg.value)?;
                    }
                    cur += step;
                    iter += 1;
                }
                Ok(last)
            }
            "rrand" => {
                let lo = self.eval_arg_num(args, 0).unwrap_or(0.0);
                let hi = self.eval_arg_num(args, 1).unwrap_or(1.0);
                Ok(TopVal::Num(self.rng.range(lo, hi)))
            }
            "exprand" => {
                let lo = self.eval_arg_num(args, 0).unwrap_or(0.01);
                let hi = self.eval_arg_num(args, 1).unwrap_or(1.0);
                Ok(TopVal::Num(self.rng.exprange(lo, hi)))
            }
            _ if is_event_class(name)
                || is_list_class(name) && self.arg_plays_events(name, args, 0) =>
            {
                let pattern = self.compile_event_pattern(call, 0)?;
                Ok(TopVal::EventPattern(pattern))
            }
            "Prout" | "Pseq" | "Pn" | "Pfin" | "Pser" | "Prand" | "Pxrand" | "Pwrand" | "Pshuf"
            | "Pwhite" | "Pexprand" | "Pbrown" | "Pgbrown" | "Pgauss" | "Pbeta" | "Pcauchy"
            | "Ppoisson" | "Pmeanrand" | "Pseries" | "Pgeom" | "Pseg" | "Penv" | "Pstep"
            | "Pstutter" | "Pdup" | "Pclump" | "Pclutch" | "Pslide" | "Pwalk" | "Pswitch"
            | "Pswitch1" | "Ppatlace" | "Pplace" | "Pindex" | "Pfunc" | "Pfuncn" | "Pkey"
            | "Pcollect" | "Pselect" | "Preject" | "Pdiff" | "Pwrap" | "Ptime" | "Plazy"
            | "Ptuple" | "Pconst" | "Prorate" | "Pdrop" | "Pfinval" | "Pif" | "Pgate" => {
                let stream = self.compile_value_stream(call, 0)?;
                Ok(TopVal::ValueStream(Box::new(stream)))
            }
            // What plays the object names the class that it does not know.
            _ if is_class_name(name) => Ok(TopVal::Expr(call.clone())),
            _ => Ok(TopVal::Nil),
        }
    }

    /// `MIDIOut(port)`
    pub(super) fn midi_out(&mut self, args: &[Arg]) -> TopVal {
        let port = self.named_arg_num(args, 0, "port").unwrap_or(0.0);
        TopVal::MidiOut(MidiOutHandle {
            port: port.clamp(0.0, 255.0) as u8,
            channel: 0,
        })
    }

    /// The beats of `Rest(dur)`.
    pub(super) fn rest_beats(&mut self, args: &[Arg]) -> f64 {
        self.named_arg_num(args, 0, "dur")
            .filter(|beats| beats.is_finite())
            .unwrap_or(1.0)
    }
}
