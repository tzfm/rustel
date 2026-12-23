use super::*;
use crate::ugen::{BUS_CHANNELS, control_channel};
use crate::ugen_compile::{find_arg, implicit_param_default};

/// Adds `value` for the control `name`. The values of an array go to the channels of the control.
pub(super) fn push_control_values(params: &mut Vec<(String, f64)>, name: &str, value: &TopVal) {
    let values = match value {
        TopVal::Array(items) => items.as_slice(),
        single => std::slice::from_ref(single),
    };
    for (channel, value) in values.iter().enumerate() {
        if let Some(v) = value.as_num() {
            params.push((control_channel(name, channel), v));
        }
    }
}

impl ProgramCompiler {
    /// The node next to which a constructor puts its new node, and on which side.
    /// `X.head(aGroup)`, `.tail`, `.before(aNode)` and `.after` take the node first.
    /// `X.new` takes `target` and `addAction` at the two given places.
    fn node_place(
        &self,
        method: &str,
        args: &[Arg],
        target_pos: usize,
        action_pos: usize,
    ) -> (Option<usize>, AddAction) {
        let (target, action) = match method {
            "head" => (find_arg(args, 0, "aGroup"), AddAction::AddToHead),
            "tail" => (find_arg(args, 0, "aGroup"), AddAction::AddToTail),
            "before" => (find_arg(args, 0, "aNode"), AddAction::AddBefore),
            "after" => (find_arg(args, 0, "aNode"), AddAction::AddAfter),
            _ => {
                let action = match find_arg(args, action_pos, "addAction").map(|e| &e.kind) {
                    Some(ExprKind::Symbol(s)) => AddAction::from_symbol(s),
                    _ => AddAction::AddToHead,
                };
                (find_arg(args, target_pos, "target"), action)
            }
        };
        (target.and_then(|e| self.extract_node_id(e)), action)
    }

    /// `Group(target, addAction)`, `Group.new`, `.head`, `.tail`, `.before` and `.after`.
    pub(super) fn eval_group_ctor(&mut self, method: &str, args: &[Arg]) -> TopVal {
        let (target_id, action) = self.node_place(method, args, 0, 1);
        TopVal::Group(self.server.create_group(target_id, action))
    }

    /// `defName` and `args` of a `Synth` constructor. All but `new` take a node before them.
    pub(super) fn synth_name_and_params(
        &mut self,
        method: &str,
        args: &[Arg],
    ) -> Result<(String, Vec<(String, f64)>), Diagnostic> {
        let name_pos = usize::from(method != "new");
        let name = find_arg(args, name_pos, "defName")
            .and_then(|e| self.eval_sym_or_str(e))
            .unwrap_or_else(|| "default".to_owned());
        let params = self.param_array_arg(args, name_pos + 1)?;
        Ok((name, params))
    }

    /// The `args` argument, an array of names and values.
    fn param_array_arg(
        &mut self,
        args: &[Arg],
        pos: usize,
    ) -> Result<Vec<(String, f64)>, Diagnostic> {
        match find_arg(args, pos, "args") {
            Some(e) => self.parse_param_array(e),
            None => Ok(Vec::new()),
        }
    }

    /// `Synth(defName, args, target, addAction)` and `Synth.new`, or
    /// `Synth.head(aGroup, defName, args)`, `.tail`, `.before` and `.after`.
    pub(super) fn eval_synth_ctor(
        &mut self,
        method: &str,
        args: &[Arg],
        span: Span,
    ) -> Result<TopVal, Diagnostic> {
        let place = self.node_place(method, args, 2, 3);
        let (synth_name, params) = self.synth_name_and_params(method, args)?;
        let def = self
            .synth_defs
            .get(&synth_name)
            .cloned()
            .unwrap_or_else(|| self.default_synth_def());
        Ok(self.start_synth(synth_name, def, params, place, span))
    }

    fn start_synth(
        &mut self,
        name: String,
        def: SynthDef,
        mut params: Vec<(String, f64)>,
        (target_id, action): (Option<usize>, AddAction),
        span: Span,
    ) -> TopVal {
        // Preserve SynthDef default `|freq = 300|` on persistent Synths when `freq` is not passed.
        if !params.iter().any(|(k, _)| k == "freq")
            && let Some((_, default_freq)) = def.controls.iter().find(|(k, _)| k == "freq")
        {
            params.push(("freq".to_owned(), *default_freq));
        }
        let id = self
            .server
            .create_synth(name.clone(), def.graph, params, target_id, action);
        self.synth_started(id, name, span)
    }

    fn synth_started(&mut self, id: usize, name: String, span: Span) -> TopVal {
        self.post(format!("-> Synth('{name}' : {id})"));
        self.push_span(span);
        TopVal::Synth { id, name }
    }

    /// The graph of a function, which stands in `expr` or in a variable. `None` is another value.
    pub(super) fn compile_function(
        &mut self,
        expr: &Expr,
    ) -> Result<Option<SynthGraph>, Diagnostic> {
        let held = match &expr.kind {
            ExprKind::Block { params, body } => {
                let outer = self.export_imported_vars();
                let (server, rng) = (&mut self.server, &mut self.rng);
                return compile_ugen_block(params, body, expr.span, &outer, server, rng).map(Some);
            }
            ExprKind::Ident(name) => self.vars.get(name),
            ExprKind::EnvVar(name) => self.env_vars.get(name),
            _ => None,
        };
        let Some(TopVal::Closure { params, body, env }) = held else {
            return Ok(None);
        };
        let (params, body, env) = (Arc::clone(params), Arc::clone(body), Arc::clone(env));
        let mut outer = self.export_imported_vars();
        let mut memo = HashMap::new();
        for (name, value) in env.iter() {
            // A variable that is gone keeps the value that the function saw.
            if !outer.contains_key(name)
                && let Some(value) = value.to_imported_memo(&mut memo)
            {
                outer.insert(name.clone(), value);
            }
        }
        let (server, rng) = (&mut self.server, &mut self.rng);
        compile_ugen_block(&params, &body, expr.span, &outer, server, rng).map(Some)
    }

    /// Starts a function or a `SynthDef` as a synth, or gives `None` for another receiver.
    /// `aFunction.play(target, outbus, fadeTime, addAction, args)`
    /// `aSynthDef.play(target, args, addAction)`
    pub(super) fn play_synth(
        &mut self,
        receiver: &Expr,
        args: &[Arg],
        span: Span,
    ) -> Result<Option<TopVal>, Diagnostic> {
        if let Some(mut graph) = self.compile_function(receiver)? {
            let has_out = graph.writes_explicit_bus;
            if !has_out
                && let Some(bus) = self.named_arg_num(args, 1, "outbus")
                && bus.is_finite()
                && bus >= 0.0
            {
                let bus = bus.round() as usize;
                graph.writes_explicit_bus =
                    graph.push_outputs(bus, BUS_CHANNELS, false, BusOutMode::Add);
            }
            let params = self.param_array_arg(args, 4)?;
            let (target, action) = match self.node_place("new", args, 0, 3) {
                (None, _) if find_arg(args, 3, "addAction").is_none() => {
                    self.function_place(&graph, &params)
                }
                place => place,
            };
            let def = SynthDef {
                name: self.server.next_function_name(),
                controls: graph.param_names(),
                graph,
            };
            let name = def.name.clone();
            // As in SuperCollider the function has a definition, which `\set` events look up.
            self.synth_defs.insert(name.clone(), def.clone());
            let id = self
                .server
                .create_function_synth(def, has_out, params, target, action);
            return Ok(Some(self.synth_started(id, name, span)));
        }
        let Some(def) = self.try_compile_synthdef(receiver)? else {
            return Ok(None);
        };
        self.post(format!("-> a SynthDef('{}')", def.name));
        self.register_synth_def(def.clone(), receiver.span)?;
        let params = self.param_array_arg(args, 1)?;
        let place = self.node_place("new", args, 0, 2);
        Ok(Some(self.start_synth(
            def.name.clone(),
            def,
            params,
            place,
            span,
        )))
    }

    pub(super) fn parse_param_array(
        &mut self,
        expr: &Expr,
    ) -> Result<Vec<(String, f64)>, Diagnostic> {
        let mut out = Vec::new();
        if let TopVal::Array(items) = self.eval_top_value(expr)? {
            for [key, value] in items.as_chunks().0 {
                if let Some(name) = key.as_str_or_sym() {
                    push_control_values(&mut out, name, value);
                }
            }
        }
        Ok(out)
    }

    pub(super) fn parse_param_pairs(
        &mut self,
        args: &[Arg],
    ) -> Result<Vec<(String, f64)>, Diagnostic> {
        let mut out = Vec::new();
        let mut i = 0;
        while i + 1 < args.len() {
            if let Some(k) = self.eval_sym_or_str(&args[i].value) {
                push_control_values(&mut out, &k, &self.eval_top_value(&args[i + 1].value)?);
            }
            i += 2;
        }
        Ok(out)
    }

    pub(super) fn extract_node_id(&self, expr: &Expr) -> Option<usize> {
        match &expr.kind {
            ExprKind::Ident(n) => match self.vars.get(n) {
                Some(TopVal::Group(g)) => Some(g.id),
                Some(TopVal::Synth { id, .. }) => Some(*id),
                _ => None,
            },
            ExprKind::EnvVar(n) => match self.env_vars.get(n) {
                Some(TopVal::Group(g)) => Some(g.id),
                Some(TopVal::Synth { id, .. }) => Some(*id),
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn extract_ndef_name(&self, expr: &Expr) -> Option<String> {
        match &expr.kind {
            ExprKind::Call { callee, args } if ident_name(callee) == Some("Ndef") => {
                args.first().and_then(|a| match &a.value.kind {
                    ExprKind::Symbol(s) | ExprKind::String(s) => Some(s.clone()),
                    _ => None,
                })
            }
            ExprKind::EnvVar(name)
                if self.jit.proxy_space_active
                    && !matches!(self.env_vars.get(name), Some(TopVal::Lane { .. })) =>
            {
                Some(name.clone())
            }
            _ => None,
        }
    }

    pub(super) fn extract_pdef_name(&self, expr: &Expr) -> Option<String> {
        match &expr.kind {
            ExprKind::Call { callee, args }
                if matches!(ident_name(callee), Some("Pdef") | Some("Pbindef")) =>
            {
                args.first().and_then(|a| match &a.value.kind {
                    ExprKind::Symbol(s) | ExprKind::String(s) => Some(s.clone()),
                    _ => None,
                })
            }
            _ => None,
        }
    }

    pub(super) fn eval_sym_or_str(&self, expr: &Expr) -> Option<String> {
        match &expr.kind {
            ExprKind::Symbol(s) | ExprKind::String(s) => Some(s.clone()),
            ExprKind::Ident(n) => self
                .vars
                .get(n)
                .and_then(TopVal::as_str_or_sym)
                .map(str::to_owned),
            ExprKind::EnvVar(n) => self
                .env_vars
                .get(n)
                .and_then(TopVal::as_str_or_sym)
                .map(str::to_owned),
            _ => None,
        }
    }

    pub(super) fn try_compile_synthdef(
        &mut self,
        expr: &Expr,
    ) -> Result<Option<SynthDef>, Diagnostic> {
        match &expr.kind {
            ExprKind::Call { callee, args } if ident_name(callee) == Some("SynthDef") => {
                self.compile_synthdef_args(args, expr.span)
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } if ident_name(receiver) == Some("SynthDef") && method == "new" => {
                self.compile_synthdef_args(args, expr.span)
            }
            _ => Ok(None),
        }
    }

    pub(super) fn compile_synthdef_args(
        &mut self,
        args: &[Arg],
        span: Span,
    ) -> Result<Option<SynthDef>, Diagnostic> {
        let Some(name_arg) = find_arg(args, 0, "name") else {
            return Err(Diagnostic {
                message: "supercollider: SynthDef requires a symbol name".to_owned(),
                offset: Some(span.start),
            });
        };
        let name = self
            .eval_sym_or_str(name_arg)
            .or_else(|| match self.eval_top_value(name_arg).ok()? {
                TopVal::Sym(s) | TopVal::Str(s) => Some(s),
                _ => None,
            })
            .ok_or_else(|| Diagnostic {
                message: "supercollider: SynthDef name must be a symbol or string".to_owned(),
                offset: Some(name_arg.span.start),
            })?;
        let Some(func_arg) = find_arg(args, 1, "ugenGraphFunc") else {
            return Err(Diagnostic {
                message: "supercollider: SynthDef requires a UGen function block".to_owned(),
                offset: Some(span.start),
            });
        };
        let ExprKind::Block { params, body } = &func_arg.kind else {
            return Err(Diagnostic {
                message: "supercollider: SynthDef body must be a `{ ... }` function block"
                    .to_owned(),
                offset: Some(func_arg.span.start),
            });
        };
        let imported = self.export_imported_vars();
        let graph = compile_synthdef_block(
            params,
            body,
            func_arg.span,
            &imported,
            &mut self.server,
            &mut self.rng,
        )?;
        let mut controls = Vec::with_capacity(params.len());
        for p in params {
            let default = p
                .default
                .as_ref()
                .and_then(|e| self.eval_top_value(e).ok())
                .filter(|v| matches!(v, TopVal::Array(_)) || v.as_num().is_some())
                .unwrap_or_else(|| TopVal::Num(implicit_param_default(&p.name)));
            push_control_values(&mut controls, &p.name, &default);
        }
        Ok(Some(SynthDef {
            name,
            controls,
            graph,
        }))
    }
}
