use super::*;
use crate::ugen_compile::find_arg;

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
        let params = match find_arg(args, name_pos + 1, "args") {
            Some(e) => self.parse_param_array(e)?,
            None => Vec::new(),
        };
        Ok((name, params))
    }

    /// `Synth(defName, args, target, addAction)` and `Synth.new`, or
    /// `Synth.head(aGroup, defName, args)`, `.tail`, `.before` and `.after`.
    pub(super) fn eval_synth_ctor(
        &mut self,
        method: &str,
        args: &[Arg],
        span: Span,
    ) -> Result<TopVal, Diagnostic> {
        let (target_id, action) = self.node_place(method, args, 2, 3);
        let (synth_name, mut params) = self.synth_name_and_params(method, args)?;
        let def = self
            .synth_defs
            .get(&synth_name)
            .cloned()
            .unwrap_or_else(|| self.default_synth_def());
        // Preserve SynthDef default `|freq = 300|` on persistent Synths when `freq` is not passed.
        if !params.iter().any(|(k, _)| k == "freq")
            && let Some((_, default_freq)) = def.controls.iter().find(|(k, _)| k == "freq")
        {
            params.push(("freq".to_owned(), *default_freq));
        }
        let id = self
            .server
            .create_synth(synth_name.clone(), def.graph, params, target_id, action);
        self.post(format!("-> Synth('{synth_name}' : {id})"));
        self.push_span(span);
        Ok(TopVal::Synth {
            id,
            name: synth_name,
        })
    }

    pub(super) fn parse_param_array(
        &mut self,
        expr: &Expr,
    ) -> Result<Vec<(String, f64)>, Diagnostic> {
        let ExprKind::Array(items) = &expr.kind else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        let mut i = 0;
        while i + 1 < items.len() {
            if let Some(k) = self.eval_sym_or_str(&items[i])
                && let Some(v) = self.eval_top_value(&items[i + 1])?.as_num()
            {
                out.push((k, v));
            }
            i += 2;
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
            if let Some(k) = self.eval_sym_or_str(&args[i].value)
                && let Some(v) = self.eval_top_value(&args[i + 1].value)?.as_num()
            {
                out.push((k, v));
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
                    && !matches!(
                        self.env_vars.get(name),
                        Some(TopVal::EventPattern(_) | TopVal::RoutineEvents(_))
                    ) =>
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
        let controls = params
            .iter()
            .map(|p| {
                let default = p
                    .default
                    .as_ref()
                    .and_then(|e| self.eval_top_value(e).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(match p.name.as_str() {
                        "freq" => 440.0,
                        "amp" => 0.25,
                        "gate" => 1.0,
                        "rq" => 0.3,
                        "cutoff" => 1200.0,
                        _ => 0.0,
                    });
                (p.name.clone(), default)
            })
            .collect();
        Ok(Some(SynthDef {
            name,
            controls,
            graph,
        }))
    }
}
