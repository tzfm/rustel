use super::*;
use crate::ugen_compile::find_arg;

/// Farthest beat at which a pattern in a `Ptpar` can start.
const MAX_START_BEAT: f64 = 1_048_576.0;

/// Classes that always give an event pattern.
pub(super) fn is_event_class(class: &str) -> bool {
    matches!(
        class,
        "Pbind"
            | "Pmono"
            | "PmonoArtic"
            | "Pdef"
            | "Pbindef"
            | "Pchain"
            | "Pbindf"
            | "Pfindur"
            | "Psync"
            | "Ppar"
            | "Ptpar"
            | "Pspawner"
            | "Padd"
            | "Paddp"
            | "Pmul"
            | "Pmulp"
            | "Pset"
            | "Psetp"
            | "Pstretch"
            | "Pstretchp"
            | "PfadeIn"
            | "PfadeOut"
            | "Psym"
            | "Pfx"
            | "Pfxb"
            | "Pgroup"
            | "Pbus"
            | "Plambda"
    )
}

/// Classes that give events or values, as the patterns in them do.
pub(super) fn is_list_class(class: &str) -> bool {
    matches!(
        class,
        "Pseq"
            | "Pser"
            | "Prand"
            | "Pxrand"
            | "Pwrand"
            | "Pshuf"
            | "Pswitch"
            | "Pslide"
            | "Pwalk"
            | "Pn"
            | "Pfin"
            | "Plazy"
    )
}

/// Methods that take a pattern out of a list or call a function. Other methods of a
/// pattern give the pattern itself.
fn gives_another_value(method: &str) -> bool {
    matches!(
        method,
        "at" | "wrapAt" | "clipAt" | "foldAt" | "first" | "last" | "choose" | "wchoose" | "value"
    )
}

/// Patterns that play once, one after the other.
fn in_order(items: Vec<Arc<EventPattern>>) -> EventPattern {
    let index = |i: usize| ValueStream::Const(PatVal::Num(i as f64));
    EventPattern::List {
        order: ValueStream::Seq {
            items: (0..items.len()).map(index).collect(),
            repeats: 1,
            offset: 0,
        },
        parts: Parts::Items(items),
    }
}

/// `Padd`, `Pset` and others take a value for each event. The classes with a `p` at the end
/// take one for each time that the pattern plays to its end.
fn changed_key(
    class: &str,
    key: String,
    op: KeyOp,
    value: ValueStream,
    inner: Arc<EventPattern>,
) -> EventPattern {
    if class.ends_with('p') {
        EventPattern::List {
            parts: Parts::Keyed { key, op, inner },
            order: value,
        }
    } else {
        EventPattern::Key {
            key,
            op,
            value,
            inner,
        }
    }
}

fn no_event_pattern(span: Span) -> Diagnostic {
    Diagnostic {
        message: "supercollider: expected a Pbind/Pmono/Pdef pattern".to_owned(),
        offset: Some(span.start),
    }
}

pub(super) fn layer_limit_err(span: Span) -> Diagnostic {
    Diagnostic {
        message: format!("supercollider: exceeds {MAX_PATTERN_LANES} parallel pattern layer limit"),
        offset: Some(span.start),
    }
}

impl ProgramCompiler {
    /// Compile an expression that gives an event pattern.
    pub(super) fn compile_event_pattern(
        &mut self,
        expr: &Expr,
        depth: usize,
    ) -> Result<Arc<EventPattern>, Diagnostic> {
        if depth >= MAX_PLAYABLE_DEPTH {
            return Err(Diagnostic {
                message: "supercollider: pattern nesting limit exceeded".to_owned(),
                offset: Some(expr.span.start),
            });
        }
        let pattern = match &expr.kind {
            // `patB <> patA` (`Pchain` operator: left overrides right in SuperCollider).
            ExprKind::Binary {
                op: BinOp::Compose,
                left,
                right,
            } => {
                let base = self.compile_event_pattern(right, depth + 1)?;
                let over = self.compile_event_pattern(left, depth + 1)?;
                Arc::new(EventPattern::Chain { base, over })
            }
            ExprKind::Call { callee, args } => {
                let class = ident_name(callee).unwrap_or("");
                self.compile_event_class(class, args, expr, depth)?
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => {
                // `Pbind.new(...)` / `Pdef(\x).quant_(4)`
                if method == "new" {
                    let class = ident_name(receiver).unwrap_or("");
                    return self.compile_event_class(class, args, expr, depth);
                }
                if gives_another_value(method) {
                    return self.evaluated_event_pattern(expr, depth);
                }
                let inner = self.compile_event_pattern(receiver, depth + 1)?;
                match method.as_str() {
                    "quant" | "quant_" => {
                        if let Some(name) = self.extract_pdef_name(receiver)
                            && let Some(quant) = self.eval_arg_num(args, 0)
                        {
                            self.insert_pdef_quant(name, quant.max(0.0), expr.span)?;
                        }
                        inner
                    }
                    "fin" => Arc::new(EventPattern::Limit {
                        count: self.event_count(args),
                        beats: None,
                        quant: None,
                        inner,
                    }),
                    "finDur" => Arc::new(EventPattern::Limit {
                        count: None,
                        beats: self.beat_limit(args, 0, Some(4.0)),
                        quant: None,
                        inner,
                    }),
                    _ => inner,
                }
            }
            ExprKind::Ident(name) => {
                let value = self.vars.get(name).cloned();
                self.event_pattern_of(value, depth)?
                    .ok_or_else(|| Diagnostic {
                        message: format!("supercollider: unknown pattern variable `{name}`"),
                        offset: Some(expr.span.start),
                    })?
            }
            ExprKind::EnvVar(name) => {
                let value = self.env_vars.get(name).cloned();
                self.event_pattern_of(value, depth)?
                    .ok_or_else(|| Diagnostic {
                        message: format!("supercollider: unknown pattern variable `~{name}`"),
                        offset: Some(expr.span.start),
                    })?
            }
            ExprKind::Group(stmts) if let [Stmt::Expr(inner)] = &stmts[..] => {
                self.compile_event_pattern(inner, depth + 1)?
            }
            _ => return self.evaluated_event_pattern(expr, depth),
        };
        Self::ensure_event_pattern(&pattern, expr.span)?;
        Ok(pattern)
    }

    /// The event pattern that an expression such as `~sections[2]` gives.
    fn evaluated_event_pattern(
        &mut self,
        expr: &Expr,
        depth: usize,
    ) -> Result<Arc<EventPattern>, Diagnostic> {
        let pattern = match self.eval_top_value(expr)? {
            // The evaluation gave the expression back.
            TopVal::Expr(_) => None,
            value => self.event_pattern_of(Some(value), depth)?,
        };
        pattern.ok_or_else(|| no_event_pattern(expr.span))
    }

    /// The event pattern that a variable or an array holds.
    pub(super) fn event_pattern_of(
        &mut self,
        value: Option<TopVal>,
        depth: usize,
    ) -> Result<Option<Arc<EventPattern>>, Diagnostic> {
        Ok(match value {
            Some(TopVal::EventPattern(pattern)) => Some(pattern),
            Some(TopVal::Expr(expr)) => Some(self.compile_event_pattern(&expr, depth + 1)?),
            Some(TopVal::Composed(over, base)) if depth < MAX_PLAYABLE_DEPTH => {
                let base = self.event_pattern_of(Some(*base), depth + 1)?;
                let over = self.event_pattern_of(Some(*over), depth + 1)?;
                base.zip(over)
                    .map(|(base, over)| Arc::new(EventPattern::Chain { base, over }))
            }
            _ => None,
        })
    }

    fn compile_event_class(
        &mut self,
        class: &str,
        args: &[Arg],
        expr: &Expr,
        depth: usize,
    ) -> Result<Arc<EventPattern>, Diagnostic> {
        Ok(Arc::new(match class {
            "Pbind" => {
                let mut spec = EventPatternSpec::default();
                self.apply_kv_pairs_to_spec(&mut spec, args)?;
                EventPattern::Bind(spec)
            }
            "Pmono" | "PmonoArtic" => {
                let mut spec = EventPatternSpec {
                    mono: true,
                    articulate: class == "PmonoArtic",
                    ..EventPatternSpec::default()
                };
                if let Some(inst_arg) = args.first()
                    && let Some(inst) = self.eval_sym_or_str(&inst_arg.value)
                {
                    spec.pairs.push((
                        "instrument".to_owned(),
                        ValueStream::Const(PatVal::Sym(inst)),
                    ));
                }
                if args.len() > 1 {
                    self.apply_kv_pairs_to_spec(&mut spec, &args[1..])?;
                }
                EventPattern::Bind(spec)
            }
            "Pdef" => {
                let name = self.pattern_name(args)?;
                if let Some(source) = find_arg(args, 1, "item") {
                    let source = self.compile_event_pattern(source, depth + 1)?;
                    self.insert_pdef(name.clone(), source, expr.span)?;
                }
                EventPattern::Named(name)
            }
            "Pbindef" => {
                let name = self.pattern_name(args)?;
                if args.len() > 1 {
                    // Only a `Pbind` keeps its other keys.
                    let mut spec = match self.jit.pdefs.get(&name).map(|source| &**source) {
                        Some(EventPattern::Bind(spec)) => spec.clone(),
                        _ => EventPatternSpec::default(),
                    };
                    self.apply_kv_pairs_to_spec(&mut spec, &args[1..])?;
                    let source = Arc::new(EventPattern::Bind(spec));
                    self.insert_pdef(name.clone(), source, expr.span)?;
                }
                EventPattern::Named(name)
            }
            "Pchain" => {
                // In SC `Pchain(override1, override2, ..., base)` evaluates rightmost first.
                let mut chain = None;
                for arg in args.iter().rev() {
                    let next = self.compile_event_pattern(&arg.value, depth + 1)?;
                    chain = Some(match chain {
                        Some(base) => Arc::new(EventPattern::Chain { base, over: next }),
                        None => next,
                    });
                }
                return Ok(chain.unwrap_or_else(|| Arc::new(EventPattern::Par(Vec::new()))));
            }
            "Pbindf" => {
                let base = self.event_arg(args, 0, depth)?;
                if args.len() < 2 {
                    return Ok(base);
                }
                let mut spec = EventPatternSpec::default();
                self.apply_kv_pairs_to_spec(&mut spec, &args[1..])?;
                EventPattern::Chain {
                    base,
                    over: Arc::new(EventPattern::Bind(spec)),
                }
            }
            "Pfindur" => EventPattern::Limit {
                count: None,
                beats: self.beat_limit(args, 0, Some(4.0)),
                quant: None,
                inner: self.event_arg(args, 1, depth)?,
            },
            "Pfin" => EventPattern::Limit {
                count: self.event_count(args),
                beats: None,
                quant: None,
                inner: self.event_arg(args, 1, depth)?,
            },
            "Psync" => EventPattern::Limit {
                count: None,
                beats: self.beat_limit(args, 2, None),
                quant: Some(self.eval_arg_num(args, 1).unwrap_or(4.0)),
                inner: self.event_arg(args, 0, depth)?,
            },
            "Pset" | "Psetp" | "Padd" | "Paddp" | "Pmul" | "Pmulp" => {
                let key = args
                    .first()
                    .and_then(|a| self.eval_sym_or_str(&a.value))
                    .unwrap_or_else(|| "mtranspose".to_owned());
                let op = match class {
                    "Pset" | "Psetp" => KeyOp::Set,
                    "Padd" | "Paddp" => KeyOp::Add,
                    _ => KeyOp::Mul,
                };
                let value = self.compile_arg_stream_or_num(args, 1, depth + 1, 0.0)?;
                let inner = self.event_arg(args, 2, depth)?;
                changed_key(class, key, op, value, inner)
            }
            "Pstretch" | "Pstretchp" => {
                let value = self.compile_arg_stream_or_num(args, 0, depth + 1, 1.0)?;
                let inner = self.event_arg(args, 1, depth)?;
                changed_key(class, "dur".to_owned(), KeyOp::Stretch, value, inner)
            }
            "PfadeIn" | "PfadeOut" => {
                let (from, to) = if class == "PfadeIn" {
                    (0.0, 1.0)
                } else {
                    (1.0, 0.0)
                };
                EventPattern::Key {
                    key: "amp".to_owned(),
                    op: KeyOp::Mul,
                    value: ValueStream::LinMap {
                        inner: Box::new(ValueStream::Time {
                            repeats: usize::MAX,
                        }),
                        srclo: 0.0,
                        srchi: self.eval_arg_num(args, 1).unwrap_or(1.0).max(1e-4),
                        dstlo: from,
                        dsthi: to,
                        src_exp: false,
                        dst_exp: false,
                    },
                    inner: self.event_arg(args, 0, depth)?,
                }
            }
            "Ppar" | "Ptpar" => {
                let parts = self.event_parts(args.first(), class == "Ptpar", depth)?;
                let together = EventPattern::Par(parts);
                if args.len() < 2 {
                    return Ok(Arc::new(together));
                }
                self.event_list("Pn", vec![Arc::new(together)], args, expr, depth)?
            }
            "Pn" => {
                let inner = self.event_arg(args, 0, depth)?;
                self.event_list(class, vec![inner], args, expr, depth)?
            }
            "Pseq" | "Pser" | "Prand" | "Pxrand" | "Pwrand" | "Pshuf" | "Pswitch" | "Pslide"
            | "Pwalk" => {
                let parts = self.event_parts(args.first(), false, depth)?;
                if parts.is_empty() {
                    return Err(Diagnostic {
                        message: format!("supercollider: `{class}` contains no event pattern"),
                        offset: Some(expr.span.start),
                    });
                }
                let items = parts.into_iter().map(|(_, part)| part).collect();
                self.event_list(class, items, args, expr, depth)?
            }
            "Psym" => match args.first() {
                Some(names) => EventPattern::List {
                    parts: Parts::Names,
                    order: self.compile_value_stream(&names.value, depth + 1)?,
                },
                None => EventPattern::Par(Vec::new()),
            },
            "Pspawner" => {
                let body = match args.first().map(|a| &a.value.kind) {
                    Some(ExprKind::Block { body, .. }) => &body[..],
                    _ => &[],
                };
                let items = self.spawned_patterns(body, depth + 1)?;
                in_order(items)
            }
            // `Plazy({ Pbind(...) })`
            "Plazy" => {
                return match args.first().map(|a| &a.value.kind) {
                    Some(ExprKind::Block { body, .. })
                        if let Some(Stmt::Expr(last)) = body.last() =>
                    {
                        self.compile_event_pattern(last, depth + 1)
                    }
                    _ => Err(no_event_pattern(expr.span)),
                };
            }
            "Pfx" | "Pfxb" => {
                if let Some(fx_arg) = args.get(1)
                    && let Some(fx_name) = self.eval_sym_or_str(&fx_arg.value)
                    && let Some(def) = self.synth_defs.get(&fx_name).cloned()
                {
                    let mut params = Vec::new();
                    let mut k = 2;
                    while k + 1 < args.len() {
                        if let Some(pk) = self.eval_sym_or_str(&args[k].value)
                            && let Some(pv) = self.eval_top_value(&args[k + 1].value)?.as_num()
                        {
                            params.push((pk, pv));
                        }
                        k += 2;
                    }
                    self.server.create_synth(
                        fx_name,
                        def.graph,
                        params,
                        None,
                        AddAction::AddToTail,
                    );
                }
                return self.event_arg(args, 0, depth);
            }
            "Pgroup" | "Pbus" | "Plambda" => return self.event_arg(args, 0, depth),
            _ => {
                return Err(Diagnostic {
                    message: format!("supercollider: unsupported pattern `{class}`"),
                    offset: Some(expr.span.start),
                });
            }
        }))
    }

    /// The name in the first argument of a `Pdef`.
    pub(super) fn pattern_name(&mut self, args: &[Arg]) -> Result<String, Diagnostic> {
        let Some(key) = find_arg(args, 0, "key") else {
            return Ok(String::new());
        };
        if let Some(name) = self.eval_sym_or_str(key) {
            return Ok(name);
        }
        let name = self.eval_top_value(key)?;
        Ok(match name.as_str_or_sym() {
            Some(name) => name.to_owned(),
            None => name.format_post(),
        })
    }

    /// The pattern that a wrapper holds. Without one it plays nothing.
    fn event_arg(
        &mut self,
        args: &[Arg],
        idx: usize,
        depth: usize,
    ) -> Result<Arc<EventPattern>, Diagnostic> {
        match args.get(idx) {
            Some(arg) => self.compile_event_pattern(&arg.value, depth + 1),
            None => Ok(Arc::new(EventPattern::Par(Vec::new()))),
        }
    }

    /// The event patterns of a list, with the beats that a `Ptpar` puts before them.
    fn event_parts(
        &mut self,
        list: Option<&Arg>,
        timed: bool,
        depth: usize,
    ) -> Result<Vec<(f64, Arc<EventPattern>)>, Diagnostic> {
        let Some(list) = list else {
            return Ok(Vec::new());
        };
        let is_time = |i: usize| timed && i.is_multiple_of(2);
        let mut values = Vec::new();
        if let ExprKind::Array(items) = &list.value.kind {
            for (i, item) in items.iter().enumerate() {
                values.push(if is_time(i) {
                    self.eval_top_value(item)?
                } else {
                    TopVal::EventPattern(self.compile_event_pattern(item, depth + 1)?)
                });
            }
        } else {
            match self.eval_top_value(&list.value)? {
                TopVal::Array(items) => values = items,
                value => values.push(value),
            }
        }
        let mut parts = Vec::with_capacity(values.len());
        let mut at = 0.0;
        for (i, value) in values.into_iter().enumerate() {
            if is_time(i) {
                let beat = value.as_num().filter(|n| n.is_finite()).unwrap_or(0.0);
                at = beat.clamp(0.0, MAX_START_BEAT);
                continue;
            }
            let pattern = self
                .event_pattern_of(Some(value), depth)?
                .ok_or_else(|| no_event_pattern(list.value.span))?;
            parts.push((at, pattern));
        }
        if parts.len() > MAX_PATTERN_LANES {
            return Err(layer_limit_err(list.value.span));
        }
        Ok(parts)
    }

    /// A list pattern of event patterns. It gives the index of the item that plays next,
    /// so it chooses items as it does with values.
    fn event_list(
        &mut self,
        class: &str,
        items: Vec<Arc<EventPattern>>,
        args: &[Arg],
        expr: &Expr,
        depth: usize,
    ) -> Result<EventPattern, Diagnostic> {
        let number = |i: usize| Expr {
            kind: ExprKind::Number(i as f64),
            span: expr.span,
        };
        let indexes = match class {
            "Pn" => number(0),
            _ => Expr {
                kind: ExprKind::Array((0..items.len()).map(number).collect()),
                span: expr.span,
            },
        };
        let mut order_args = vec![Arg {
            name: None,
            value: indexes,
            span: expr.span,
        }];
        order_args.extend_from_slice(&args[1..]);
        let order = self.compile_pattern_class(class, &order_args, depth + 1, expr)?;
        Ok(EventPattern::List {
            parts: Parts::Items(items),
            order,
        })
    }

    /// The patterns that the body of a `Pspawner` starts, in the order that they play.
    fn spawned_patterns(
        &mut self,
        body: &[Stmt],
        depth: usize,
    ) -> Result<Vec<Arc<EventPattern>>, Diagnostic> {
        let mut items = Vec::new();
        // What plays together with the rest of the body.
        let mut parts = Vec::new();
        let mut clock = 0.0;
        for (i, stmt) in body.iter().enumerate() {
            let Stmt::Expr(Expr {
                kind: ExprKind::MethodCall { method, args, .. },
                ..
            }) = stmt
            else {
                continue;
            };
            match method.as_str() {
                "wait" => clock += self.beat_limit(args, 0, None).unwrap_or(0.0),
                "par" => {
                    let delay = self.beat_limit(args, 1, None).unwrap_or(0.0);
                    parts.push((clock + delay, self.event_arg(args, 0, depth)?));
                }
                // The rest of the body waits for the end of the pattern.
                "seq" => {
                    let pattern = self.event_arg(args, 0, depth)?;
                    if parts.is_empty() {
                        items.push(Arc::new(EventPattern::Par(vec![(clock, pattern)])));
                        clock = 0.0;
                        continue;
                    }
                    let mut rest = vec![pattern];
                    rest.extend(self.spawned_patterns(&body[i + 1..], depth + 1)?);
                    parts.push((clock, Arc::new(in_order(rest))));
                    break;
                }
                _ => {}
            }
        }
        if !parts.is_empty() {
            items.push(Arc::new(EventPattern::Par(parts)));
        }
        Ok(items)
    }

    /// The number of events in the first argument of a `Pfin`. `None` for `inf`.
    fn event_count(&mut self, args: &[Arg]) -> Option<usize> {
        let count = self.eval_arg_num(args, 0).unwrap_or(4.0);
        (count != f64::INFINITY).then(|| count.max(0.0) as usize)
    }

    /// A number of beats. `None` for `inf`.
    fn beat_limit(&mut self, args: &[Arg], idx: usize, default: Option<f64>) -> Option<f64> {
        let beats = self.eval_arg_num(args, idx).or(default)?;
        beats.is_finite().then(|| beats.max(0.0))
    }

    /// True for an expression that gives an event pattern or a list of them. `Pseq` and
    /// others play events or values, and their first item says which.
    pub(super) fn plays_events(&self, expr: &Expr, depth: usize) -> bool {
        if depth >= MAX_PLAYABLE_DEPTH {
            return false;
        }
        let depth = depth + 1;
        let is_value = |value: Option<&TopVal>| match value {
            Some(TopVal::Array(items)) => matches!(items.first(), Some(TopVal::EventPattern(_))),
            Some(TopVal::Expr(expr)) => self.plays_events(expr, depth),
            Some(TopVal::Closure { body, .. }) => self.ends_with_events(body, depth),
            Some(TopVal::Composed(over, _)) => matches!(**over, TopVal::EventPattern(_)),
            value => matches!(value, Some(TopVal::EventPattern(_))),
        };
        match &expr.kind {
            ExprKind::Ident(name) => is_value(self.vars.get(name)),
            ExprKind::EnvVar(name) => is_value(self.env_vars.get(name)),
            ExprKind::Array(items) => items.first().is_some_and(|e| self.plays_events(e, depth)),
            ExprKind::Group(body) | ExprKind::Block { body, .. } => {
                self.ends_with_events(body, depth)
            }
            ExprKind::Binary { left, right, .. } => {
                self.plays_events(left, depth) || self.plays_events(right, depth)
            }
            ExprKind::Index { receiver, .. } => self.plays_events(receiver, depth),
            ExprKind::Call { callee, args } => {
                let class = ident_name(callee).unwrap_or("");
                is_event_class(class)
                    || is_list_class(class) && self.arg_plays_events(class, args, depth)
            }
            ExprKind::MethodCall { receiver, args, .. } => {
                let class = ident_name(receiver).unwrap_or("");
                is_event_class(class)
                    || self.plays_events(receiver, depth)
                    || self.arg_plays_events(class, args, depth)
            }
            _ => false,
        }
    }

    fn ends_with_events(&self, body: &[Stmt], depth: usize) -> bool {
        matches!(body.last(), Some(Stmt::Expr(last)) if self.plays_events(last, depth))
    }

    /// True when the argument that holds the patterns of `class` gives event patterns.
    pub(super) fn arg_plays_events(&self, class: &str, args: &[Arg], depth: usize) -> bool {
        // `Pfin(count, pattern)` and `Array.fill(count, { pattern })`.
        let idx = usize::from(matches!(class, "Pfin" | "Array" | "List"));
        args.get(idx)
            .is_some_and(|arg| self.plays_events(&arg.value, depth))
    }

    pub(super) fn apply_kv_pairs_to_spec(
        &mut self,
        spec: &mut EventPatternSpec,
        args: &[Arg],
    ) -> Result<(), Diagnostic> {
        // Support `Pbind(*[instrument: \gabberkick, amp: 0.2, ...])` splat array syntax!
        if args.len() == 1
            && let ExprKind::Unary {
                op: UnaryOp::Splat,
                expr: inner,
            } = &args[0].value.kind
            && let ExprKind::Array(items) = &inner.kind
        {
            let unpacked: Vec<Arg> = items
                .iter()
                .map(|e| Arg {
                    name: None,
                    value: e.clone(),
                    span: e.span,
                })
                .collect();
            return self.apply_kv_pairs_to_spec(spec, &unpacked);
        }
        let mut i = 0;
        while i + 1 < args.len() {
            // Multi-key tuple binding: `[\freq, \dur], Pseq([[440, 0.5], [\, 1]], inf)`
            // Draw the tuple stream once under a hidden key so every projected key reads
            // from the same drawn tuple instead of advancing independent cursors.
            if let ExprKind::Array(key_exprs) = &args[i].value.kind {
                let keys: Vec<String> = key_exprs
                    .iter()
                    .filter_map(|e| self.eval_sym_or_str(e))
                    .collect();
                let stream = self.compile_value_stream(&args[i + 1].value, 0)?;
                // Remove any earlier entries for the projected keys so `hidden_key` is always
                // evaluated before every projection in the same event.
                for key in &keys {
                    spec.pairs.retain(|(k, _)| k != key);
                }
                let hidden_key = format!("__tuple_{}", spec.pairs.len());
                spec.pairs.push((hidden_key.clone(), stream));
                for (k_idx, key) in keys.into_iter().enumerate() {
                    let src_key = hidden_key.clone();
                    let proj = ValueStream::Func {
                        func: Arc::new(move |ev, _, _, _| match ev.get(&src_key) {
                            Some(PatVal::Array(arr)) => {
                                arr.get(k_idx).cloned().unwrap_or(PatVal::Num(0.0))
                            }
                            Some(other) => other.clone(),
                            None => PatVal::Num(0.0),
                        }),
                        repeats: usize::MAX,
                        input: None,
                    };
                    spec.pairs.push((key, proj));
                }
                Self::ensure_pattern_spec(spec, args[i].span)?;
                i += 2;
                continue;
            }
            let key = self
                .eval_sym_or_str(&args[i].value)
                .ok_or_else(|| Diagnostic {
                    message: "supercollider: Pbind keys must be symbols".to_owned(),
                    offset: Some(args[i].span.start),
                })?;
            let stream = self.compile_value_stream(&args[i + 1].value, 0)?;
            if let Some(existing) = spec.pairs.iter_mut().find(|(k, _)| k == &key) {
                existing.1 = stream;
            } else {
                spec.pairs.push((key, stream));
            }
            Self::ensure_pattern_spec(spec, args[i].span)?;
            i += 2;
        }
        Ok(())
    }
}
