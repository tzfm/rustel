use super::*;

impl<'r> GraphBuilder<'r> {
    pub(super) fn eval_val(&mut self, expr: &Expr) -> Result<GraphVal, Diagnostic> {
        match &expr.kind {
            ExprKind::Number(n) => Ok(GraphVal::Sig(Signal::Mono(self.push_const(*n, expr.span)?))),
            ExprKind::Bool(b) => Ok(GraphVal::Bool(*b)),
            ExprKind::Nil => Ok(GraphVal::Sig(Signal::Mono(
                self.push_const(0.0, expr.span)?,
            ))),
            ExprKind::Inf => Ok(GraphVal::Sig(Signal::Mono(
                self.push_const(1e9, expr.span)?,
            ))),
            ExprKind::EnvVar(name) => {
                let key = format!("~{name}");
                if let Some(val) = self.locals.get(&key).or_else(|| self.locals.get(name)) {
                    return Ok(val.clone());
                }
                Ok(GraphVal::Sig(Signal::Mono(
                    self.push_const(0.0, expr.span)?,
                )))
            }
            ExprKind::Ident(name) => {
                if let Some(val) = self.locals.get(name) {
                    return Ok(val.clone());
                }
                match name.as_str() {
                    "freq" => Ok(GraphVal::Sig(Signal::Mono(self.push(
                        Rate::Control,
                        UgenOp::Freq,
                        expr.span,
                    )?))),
                    "gate" => Ok(GraphVal::Sig(Signal::Mono(self.push(
                        Rate::Control,
                        UgenOp::Gate,
                        expr.span,
                    )?))),
                    "pi" => Ok(GraphVal::Sig(Signal::Mono(
                        self.push_const(std::f64::consts::PI, expr.span)?,
                    ))),
                    _ => Err(Diagnostic {
                        message: format!(
                            "supercollider: unknown identifier `{name}` in UGen graph"
                        ),
                        offset: Some(expr.span.start),
                    }),
                }
            }
            ExprKind::Block { params, body } => Ok(GraphVal::Closure {
                params: Arc::from(params.as_slice()),
                body: Arc::from(body.as_slice()),
                env: Arc::new(self.locals.clone()),
            }),
            ExprKind::Array(items) => {
                let mut vals = Vec::with_capacity(items.len());
                let mut weight = 1usize;
                for item in items {
                    let val = self.eval_val(item)?;
                    weight = weight.saturating_add(graph_val_weight(&val));
                    if weight > MAX_EVAL_VALUES {
                        return Err(Diagnostic {
                            message: "supercollider: expression value limit exceeded".to_owned(),
                            offset: Some(expr.span.start),
                        });
                    }
                    vals.push(val);
                }
                Ok(GraphVal::List(vals))
            }
            ExprKind::SteppedRange { start, second, end } => {
                let a = self.eval_const_num_in_graph(start).unwrap_or(0.0);
                let b = self.eval_const_num_in_graph(second).unwrap_or(a + 1.0);
                let c = self.eval_const_num_in_graph(end).unwrap_or(b);
                let step = b - a;
                let mut out = Vec::new();
                if step.abs() > 1e-12 {
                    let mut cur = a;
                    while out.len() < MAX_DUP_VOICES
                        && ((step > 0.0 && cur <= c + 1e-9) || (step < 0.0 && cur >= c - 1e-9))
                    {
                        let id = self.push_const(cur, expr.span)?;
                        out.push(GraphVal::Sig(Signal::Mono(id)));
                        cur += step;
                    }
                }
                Ok(GraphVal::List(out))
            }
            ExprKind::ListComp { body, clauses } => {
                let mut out = Vec::new();
                self.eval_list_comp_graph(body, clauses, 0, &mut out)?;
                Ok(GraphVal::List(out))
            }
            ExprKind::Group(stmts) => self.eval_stmt_list(stmts, expr.span),
            ExprKind::Assign { target, value } => {
                let val = self.eval_val(value)?;
                match target {
                    AssignTarget::Ident(name) => {
                        self.locals.insert(name.clone(), val.clone());
                    }
                    AssignTarget::EnvVar(name) => {
                        self.locals.insert(format!("~{name}"), val.clone());
                    }
                    AssignTarget::Index { .. } | AssignTarget::Prop { .. } => {}
                }
                Ok(val)
            }
            ExprKind::Index { receiver, index } => {
                let recv = self.eval_val(receiver)?;
                let idx = self.eval_const_num_in_graph(index).unwrap_or(0.0).max(0.0) as usize;
                match recv {
                    GraphVal::Sig(Signal::Multi(chs)) => {
                        let ch = chs.get(idx).or_else(|| chs.first()).copied().unwrap_or(0);
                        Ok(GraphVal::Sig(Signal::Mono(ch)))
                    }
                    GraphVal::Sig(Signal::Mono(id)) => Ok(GraphVal::Sig(Signal::Mono(id))),
                    GraphVal::List(items) => Ok(items
                        .get(idx)
                        .or_else(|| items.first())
                        .cloned()
                        .unwrap_or(GraphVal::Sig(Signal::Mono(0)))),
                    _ => Err(Diagnostic {
                        message: "supercollider: cannot index non-array value".to_owned(),
                        offset: Some(expr.span.start),
                    }),
                }
            }
            ExprKind::Unary {
                op: UnaryOp::Neg,
                expr: inner,
            } => {
                let sig = self.eval_expr(inner)?;
                Ok(GraphVal::Sig(self.map_unary(
                    &sig,
                    expr.span,
                    UgenOp::Neg,
                )?))
            }
            ExprKind::Unary {
                op: UnaryOp::Splat,
                expr: inner,
            } => self.eval_val(inner),
            ExprKind::AdverbBinary {
                op,
                adverb,
                left,
                right,
            } => {
                let l = self.eval_val(left)?;
                let r = self.eval_val(right)?;
                let ls = l
                    .into_signal()
                    .unwrap_or(Signal::Mono(self.push_const(0.0, expr.span)?));
                let rs = r
                    .into_signal()
                    .unwrap_or(Signal::Mono(self.push_const(0.0, expr.span)?));
                if *adverb == 't' || *adverb == 'x' {
                    let lch = ls.channels();
                    let rch = rs.channels();
                    let mut out_chs =
                        Vec::with_capacity((lch.len() * rch.len()).min(MAX_DUP_VOICES));
                    for &a in &lch {
                        for &b in &rch {
                            if out_chs.len() >= MAX_DUP_VOICES {
                                break;
                            }
                            let node_op = match op {
                                BinOp::Sub => UgenOp::Sub(a, b),
                                BinOp::Mul => UgenOp::Mul(a, b),
                                BinOp::Div => UgenOp::Div(a, b),
                                BinOp::Mod => UgenOp::Mod(a, b),
                                BinOp::Pow => UgenOp::Pow(a, b),
                                _ => UgenOp::Add(a, b),
                            };
                            out_chs.push(self.push_inferred(node_op, expr.span)?);
                        }
                    }
                    return Ok(GraphVal::Sig(if out_chs.len() == 1 {
                        Signal::Mono(out_chs[0])
                    } else {
                        Signal::Multi(out_chs)
                    }));
                }
                let node_sig = self.map_binary(&ls, &rs, expr.span, |a, b| match op {
                    BinOp::Sub => UgenOp::Sub(a, b),
                    BinOp::Mul => UgenOp::Mul(a, b),
                    BinOp::Div => UgenOp::Div(a, b),
                    BinOp::Mod => UgenOp::Mod(a, b),
                    BinOp::Pow => UgenOp::Pow(a, b),
                    _ => UgenOp::Add(a, b),
                })?;
                Ok(GraphVal::Sig(node_sig))
            }
            ExprKind::Binary { op, left, right } => {
                if *op == BinOp::Coalesce {
                    return if matches!(left.kind, ExprKind::Nil) {
                        self.eval_val(right)
                    } else {
                        self.eval_val(left)
                    };
                }
                if *op == BinOp::At {
                    let lv = self.eval_val(left)?;
                    let rv = self.eval_val(right)?;
                    let idx = rv
                        .into_signal()
                        .and_then(|s| self.const_val(s.first()))
                        .unwrap_or(0.0_f64)
                        .max(0.0) as usize;
                    return Ok(match lv {
                        GraphVal::List(items) => {
                            if items.is_empty() {
                                GraphVal::Sig(Signal::Mono(self.push_const(0.0, expr.span)?))
                            } else {
                                items[idx % items.len()].clone()
                            }
                        }
                        GraphVal::Sig(Signal::Multi(chs)) => {
                            GraphVal::Sig(Signal::Mono(chs[idx % chs.len()]))
                        }
                        other => other,
                    });
                }
                if *op == BinOp::Compose {
                    let l = self.eval_val(left)?;
                    let r = self.eval_val(right)?;
                    return Ok(GraphVal::Composed(Box::new(l), Box::new(r)));
                }
                if *op == BinOp::Dup {
                    let count = self
                        .eval_const_num_in_graph(right)
                        .filter(|n| n.is_finite())
                        .unwrap_or(2.0)
                        .clamp(1.0, MAX_DUP_VOICES as f64) as usize;
                    return self.eval_dup(left, count, expr.span);
                }
                if *op == BinOp::Concat {
                    let l = self.eval_val(left)?;
                    let r = self.eval_val(right)?;
                    let mut items = match l {
                        GraphVal::List(v) => v,
                        GraphVal::Sig(sig) => sig
                            .channels()
                            .into_iter()
                            .map(|id| GraphVal::Sig(Signal::Mono(id)))
                            .collect(),
                        other => vec![other],
                    };
                    match r {
                        GraphVal::List(v) => items.extend(v),
                        GraphVal::Sig(sig) => items.extend(
                            sig.channels()
                                .into_iter()
                                .map(|id| GraphVal::Sig(Signal::Mono(id))),
                        ),
                        other => items.push(other),
                    }
                    return checked_list(items, expr.span);
                }
                let l_val = self.eval_val(left)?;
                let r_val = self.eval_val(right)?;
                if let GraphVal::Demand(ref spec) = l_val
                    && let Some(c) = self.eval_const_num_in_graph(right)
                {
                    let inner = spec.clone();
                    let wrapped = match op {
                        BinOp::Add => DemandSpec::Affine {
                            inner,
                            mul: 1.0,
                            add: c,
                        },
                        BinOp::Sub => DemandSpec::Affine {
                            inner,
                            mul: 1.0,
                            add: -c,
                        },
                        BinOp::Mul => DemandSpec::Affine {
                            inner,
                            mul: c,
                            add: 0.0,
                        },
                        BinOp::Div if c.abs() > 1e-12 => DemandSpec::Affine {
                            inner,
                            mul: 1.0 / c,
                            add: 0.0,
                        },
                        _ => *inner,
                    };
                    return Ok(GraphVal::Demand(Box::new(wrapped)));
                }
                if let GraphVal::Demand(ref spec) = r_val
                    && let Some(c) = self.eval_const_num_in_graph(left)
                {
                    let inner = spec.clone();
                    let wrapped = match op {
                        BinOp::Add => DemandSpec::Affine {
                            inner,
                            mul: 1.0,
                            add: c,
                        },
                        BinOp::Sub => DemandSpec::Affine {
                            inner,
                            mul: -1.0,
                            add: c,
                        },
                        BinOp::Mul => DemandSpec::Affine {
                            inner,
                            mul: c,
                            add: 0.0,
                        },
                        _ => *inner,
                    };
                    return Ok(GraphVal::Demand(Box::new(wrapped)));
                }
                let l = l_val.into_signal().ok_or_else(|| Diagnostic {
                    message: "supercollider: expected signal on left side of operator".to_owned(),
                    offset: Some(left.span.start),
                })?;
                let r = r_val.into_signal().ok_or_else(|| Diagnostic {
                    message: "supercollider: expected signal on right side of operator".to_owned(),
                    offset: Some(right.span.start),
                })?;
                Ok(GraphVal::Sig(self.map_binary(
                    &l,
                    &r,
                    expr.span,
                    |a, b| match op {
                        BinOp::Add => UgenOp::Add(a, b),
                        BinOp::Sub => UgenOp::Sub(a, b),
                        BinOp::Mul => UgenOp::Mul(a, b),
                        BinOp::Div => UgenOp::Div(a, b),
                        BinOp::Mod => UgenOp::Mod(a, b),
                        BinOp::Pow => UgenOp::Pow(a, b),
                        _ => UgenOp::Add(a, b),
                    },
                )?))
            }
            ExprKind::Call { callee, args } => self.eval_call(callee, args, expr.span),
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => self.eval_method_call(receiver, method, args, expr.span),
            ExprKind::String(s) => Ok(GraphVal::Str(s.clone())),
            ExprKind::Symbol(_) => Ok(GraphVal::Sig(Signal::Mono(
                self.push_const(0.0, expr.span)?,
            ))),
            _ => Err(Diagnostic {
                message: "supercollider: unsupported expression inside UGen graph".to_owned(),
                offset: Some(expr.span.start),
            }),
        }
    }

    pub(super) fn eval_dup(
        &mut self,
        target: &Expr,
        count: usize,
        span: Span,
    ) -> Result<GraphVal, Diagnostic> {
        if let ExprKind::Block { params, body } = &target.kind {
            let capped = count.clamp(1, MAX_DUP_VOICES);
            let mut chs = Vec::with_capacity(capped);
            let saved = self.locals.clone();
            for i in 0..capped {
                if let Some(first_param) = params.first() {
                    let idx_id = self.push_const(i as f64, first_param.span)?;
                    self.locals.insert(
                        first_param.name.clone(),
                        GraphVal::Sig(Signal::Mono(idx_id)),
                    );
                }
                let v = self.eval_stmt_list(body, span)?;
                if let Some(sig) = v.into_signal() {
                    chs.extend(sig.channels());
                }
                self.locals = saved.clone();
            }
            if chs.is_empty() {
                return Err(Diagnostic {
                    message: "supercollider: dup block produced no signal".to_owned(),
                    offset: Some(span.start),
                });
            }
            return Ok(GraphVal::Sig(if chs.len() == 1 {
                Signal::Mono(chs[0])
            } else {
                Signal::Multi(chs)
            }));
        }
        let sig = self.eval_expr(target)?;
        let base = sig.first();
        Ok(GraphVal::Sig(Signal::Multi(vec![base; count.clamp(1, 16)])))
    }

    pub(super) fn eval_list_comp_graph(
        &mut self,
        body: &Expr,
        clauses: &[CompClause],
        idx: usize,
        out: &mut Vec<GraphVal>,
    ) -> Result<(), Diagnostic> {
        if out.len() >= MAX_DUP_VOICES || self.list_comp_iters >= MAX_LIST_COMP_ITERS {
            return Ok(());
        }
        self.list_comp_iters = self.list_comp_iters.saturating_add(1);
        let Some(clause) = clauses.get(idx) else {
            out.push(self.eval_val(body)?);
            return Ok(());
        };
        match clause {
            CompClause::Bind { name, iter } => {
                let iter_val = self.eval_val(iter)?;
                let items = match iter_val {
                    GraphVal::List(items) => items,
                    GraphVal::Sig(sig) => sig
                        .channels()
                        .into_iter()
                        .map(|id| GraphVal::Sig(Signal::Mono(id)))
                        .collect(),
                    other => vec![other],
                };
                for item in items.into_iter().take(64) {
                    if out.len() >= MAX_DUP_VOICES || self.list_comp_iters >= MAX_LIST_COMP_ITERS {
                        break;
                    }
                    let saved = self.locals.insert(name.clone(), item);
                    let res = self.eval_list_comp_graph(body, clauses, idx + 1, out);
                    match saved {
                        Some(prev) => {
                            self.locals.insert(name.clone(), prev);
                        }
                        None => {
                            self.locals.remove(name);
                        }
                    }
                    res?;
                }
                Ok(())
            }
            CompClause::Guard(cond) => {
                let passed = match self.eval_val(cond)? {
                    GraphVal::Bool(b) => b,
                    GraphVal::Sig(s) => self.const_val(s.first()).unwrap_or(0.0) != 0.0,
                    _ => true,
                };
                if passed {
                    self.eval_list_comp_graph(body, clauses, idx + 1, out)?;
                }
                Ok(())
            }
            CompClause::Let { name, value } => {
                let v = self.eval_val(value)?;
                let saved = self.locals.insert(name.clone(), v);
                let res = self.eval_list_comp_graph(body, clauses, idx + 1, out);
                match saved {
                    Some(prev) => {
                        self.locals.insert(name.clone(), prev);
                    }
                    None => {
                        self.locals.remove(name);
                    }
                }
                res
            }
        }
    }

    pub(super) fn eval_call(
        &mut self,
        callee: &Expr,
        args: &[Arg],
        span: Span,
    ) -> Result<GraphVal, Diagnostic> {
        if let Some(name) = ident_name(callee) {
            match name {
                "if" => {
                    let cond = args
                        .first()
                        .map(|a| self.eval_val(&a.value))
                        .transpose()?
                        .is_some_and(|v| v.as_bool());
                    let branch = if cond { args.get(1) } else { args.get(2) };
                    let Some(branch_arg) = branch else {
                        return Ok(GraphVal::Sig(Signal::Mono(self.push_const(0.0, span)?)));
                    };
                    if let ExprKind::Block { body, .. } = &branch_arg.value.kind {
                        return self.eval_stmt_list(body, branch_arg.span);
                    }
                    return self.eval_val(&branch_arg.value);
                }
                "Rand" | "rrand" => {
                    let lo = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(0.0);
                    let hi = args
                        .get(1)
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(1.0);
                    let val = self.rng.range(lo, hi);
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(val, span)?)));
                }
                "ExpRand" | "exprand" => {
                    let lo = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(0.01);
                    let hi = args
                        .get(1)
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(1.0);
                    let val = self.rng.exprange(lo, hi);
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(val, span)?)));
                }
                "Mix" | "sum" => {
                    return Ok(GraphVal::Sig(self.eval_ugen_ctor(
                        "Mix",
                        Rate::Audio,
                        args,
                        span,
                    )?));
                }
                "mean" | "product" => {
                    if let Some(arg) = args.first() {
                        let sig = self.eval_expr(&arg.value)?;
                        let chs = sig.channels();
                        let Some(&first) = chs.first() else {
                            return Ok(GraphVal::Sig(Signal::Mono(self.push_const(0.0, span)?)));
                        };
                        let mut acc = first;
                        for &ch in &chs[1..] {
                            acc = self.push_inferred(
                                if name == "product" {
                                    UgenOp::Mul(acc, ch)
                                } else {
                                    UgenOp::Add(acc, ch)
                                },
                                span,
                            )?;
                        }
                        if name == "mean" && chs.len() > 1 {
                            let inv = self.push_const(1.0 / chs.len() as f64, span)?;
                            acc = self.push_inferred(UgenOp::Mul(acc, inv), span)?;
                        }
                        return Ok(GraphVal::Sig(Signal::Mono(acc)));
                    }
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(0.0, span)?)));
                }
                "Env" => {
                    let env_expr = Expr {
                        kind: ExprKind::Call {
                            callee: Box::new(callee.clone()),
                            args: args.to_vec(),
                        },
                        span,
                    };
                    let shape = self.parse_env_shape_in_graph(&env_expr)?;
                    return Ok(GraphVal::Env(EnvVal::new(shape)));
                }
                "Dseq" | "Dser" | "Drand" | "Dwrand" | "Dwhite" | "Diwhite" | "Dbrown"
                | "Dibrown" | "Dxrand" | "Dshuf" | "Dseries" | "Dgeom" | "Dstutter" | "Dswitch"
                | "Dswitch1" | "Dpoll" | "Dbufrd" => {
                    let d_expr = Expr {
                        kind: ExprKind::Call {
                            callee: Box::new(callee.clone()),
                            args: args.to_vec(),
                        },
                        span,
                    };
                    let spec = self.extract_demand_spec(&d_expr);
                    return Ok(GraphVal::Demand(Box::new(spec)));
                }
                "IRand" => {
                    let lo = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(0.0);
                    let hi = args
                        .get(1)
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(10.0);
                    let val = self.rng.range(lo, hi + 0.999).floor();
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(val, span)?)));
                }
                "linrand" => {
                    let hi = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(1.0);
                    let val = self.rng.unit().min(self.rng.unit()) * hi;
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(val, span)?)));
                }
                "bilinrand" => {
                    let hi = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(1.0);
                    let val = (self.rng.unit() - self.rng.unit()) * hi;
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(val, span)?)));
                }
                "sum3rand" => {
                    let hi = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(1.0);
                    let u = (self.rng.unit() + self.rng.unit() + self.rng.unit()) / 3.0;
                    let val = (u * 2.0 - 1.0) * hi;
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(val, span)?)));
                }
                "rand" => {
                    let hi = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(1.0);
                    let val = self.rng.unit() * hi;
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(val, span)?)));
                }
                "rand2" => {
                    let hi = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(1.0);
                    let val = (self.rng.unit() * 2.0 - 1.0) * hi;
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(val, span)?)));
                }
                "sin" | "cos" | "tan" | "abs" | "sqrt" | "exp" | "log" | "log2" | "log10"
                | "tanh" | "midicps" | "cpsmidi" | "dbamp" | "ampdb" | "floor" | "ceil" => {
                    let input = self.arg_or_const(args, 0, "x", 0.0, span)?;
                    let sig = match name {
                        "sin" => self.map_unary(&input, span, UgenOp::Sin)?,
                        "cos" => self.map_unary(&input, span, UgenOp::Cos)?,
                        "tan" => self.map_unary(&input, span, UgenOp::Tan)?,
                        "abs" => self.map_unary(&input, span, UgenOp::Abs)?,
                        "sqrt" => self.map_unary(&input, span, UgenOp::Sqrt)?,
                        "exp" => self.map_unary(&input, span, UgenOp::Exp)?,
                        "log" => self.map_unary(&input, span, UgenOp::Log)?,
                        "log2" => self.map_unary(&input, span, UgenOp::Log2)?,
                        "log10" => self.map_unary(&input, span, UgenOp::Log10)?,
                        "tanh" => self.map_unary(&input, span, UgenOp::Tanh)?,
                        "midicps" => self.map_unary(&input, span, UgenOp::MidiCps)?,
                        "cpsmidi" => self.map_unary(&input, span, UgenOp::CpsMidi)?,
                        "dbamp" => self.map_unary(&input, span, UgenOp::DbAmp)?,
                        "ampdb" => self.map_unary(&input, span, UgenOp::AmpDb)?,
                        "floor" => self.map_unary(&input, span, UgenOp::Floor)?,
                        _ => self.map_unary(&input, span, UgenOp::Ceil)?,
                    };
                    return Ok(GraphVal::Sig(sig));
                }
                "min" | "max" => {
                    let a = self.arg_or_const(args, 0, "a", 0.0, span)?;
                    let b = self.arg_or_const(args, 1, "b", 0.0, span)?;
                    let sig = if name == "min" {
                        self.map_binary(&a, &b, span, UgenOp::Min)?
                    } else {
                        self.map_binary(&a, &b, span, UgenOp::Max)?
                    };
                    return Ok(GraphVal::Sig(sig));
                }
                "Ref" => {
                    if let Some(a) = args.first() {
                        return self.eval_val(&a.value);
                    }
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(0.0, span)?)));
                }
                "FFT" => {
                    let input = self.arg_or_const(args, 1, "in", 0.0, span)?;
                    return Ok(GraphVal::Sig(input));
                }
                "IFFT" => {
                    let chain = self.arg_or_const(args, 0, "buffer", 0.0, span)?;
                    return Ok(GraphVal::Sig(chain));
                }
                pv if pv.starts_with("PV_") => {
                    let chain = self.arg_or_const(args, 0, "buffer", 0.0, span)?;
                    return Ok(GraphVal::Sig(chain));
                }
                "LocalBuf" => {
                    let frames = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(2048.0)
                        .clamp(16.0, 480_000.0) as usize;
                    let channels = args
                        .get(1)
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(1.0)
                        .clamp(1.0, 2.0) as usize;
                    let bufnum = self.server.alloc_buffer(|id| BufferRequest::Alloc {
                        bufnum: id,
                        frames,
                        channels,
                    });
                    return Ok(GraphVal::Sig(Signal::Mono(
                        self.push_const(bufnum as f64, span)?,
                    )));
                }
                _ => {}
            }
        }
        Err(Diagnostic {
            message: "supercollider: unsupported function call inside UGen graph".to_owned(),
            offset: Some(span.start),
        })
    }

    pub(super) fn call_graph_val(
        &mut self,
        func: GraphVal,
        arg_vals: Vec<GraphVal>,
        span: Span,
    ) -> Result<GraphVal, Diagnostic> {
        match func {
            GraphVal::Closure { params, body, env } => {
                if self.call_depth >= MAX_CLOSURE_CALL_DEPTH {
                    return Err(Diagnostic {
                        message: "supercollider: closure call depth limit exceeded".to_owned(),
                        offset: Some(span.start),
                    });
                }
                self.call_depth += 1;
                let saved = std::mem::replace(&mut self.locals, env.as_ref().clone());
                let result = (|| {
                    for (i, p) in params.iter().enumerate() {
                        let val = if let Some(v) = arg_vals.get(i) {
                            v.clone()
                        } else if let Some(def) = &p.default {
                            self.eval_val(def)?
                        } else {
                            GraphVal::Sig(Signal::Mono(self.push_const(0.0, p.span)?))
                        };
                        self.locals.insert(p.name.clone(), val);
                    }
                    self.eval_stmt_list(&body, span)
                })();
                self.locals = saved;
                self.call_depth -= 1;
                result
            }
            GraphVal::Composed(outer, inner) => {
                if self.compose_depth >= MAX_COMPOSE_DEPTH {
                    return Ok(arg_vals
                        .into_iter()
                        .next()
                        .unwrap_or(GraphVal::Sig(Signal::Mono(0))));
                }
                self.compose_depth += 1;
                let mid = self.call_graph_val(*inner, arg_vals, span)?;
                let res = self.call_graph_val(*outer, vec![mid], span);
                self.compose_depth -= 1;
                res
            }
            _ => Err(Diagnostic {
                message: "supercollider: value is not callable".to_owned(),
                offset: Some(span.start),
            }),
        }
    }
}
