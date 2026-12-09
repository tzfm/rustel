use super::*;

impl ProgramCompiler {
    pub(super) fn eval_top_value(&mut self, expr: &Expr) -> Result<TopVal, Diagnostic> {
        self.bump_step(expr.span)?;
        match &expr.kind {
            ExprKind::Number(n) => Ok(TopVal::Num(*n)),
            ExprKind::Bool(b) => Ok(TopVal::Bool(*b)),
            ExprKind::Symbol(s) => Ok(TopVal::Sym(s.clone())),
            ExprKind::String(s) => Ok(TopVal::Str(s.clone())),
            ExprKind::Nil => Ok(TopVal::Nil),
            ExprKind::Inf => Ok(TopVal::Num(f64::INFINITY)),
            ExprKind::Ident(name) => Ok(self.vars.get(name).cloned().unwrap_or_else(|| {
                if name == "pi" {
                    TopVal::Num(std::f64::consts::PI)
                } else {
                    TopVal::Expr(expr.clone())
                }
            })),
            ExprKind::EnvVar(name) => Ok(self
                .env_vars
                .get(name)
                .cloned()
                .unwrap_or_else(|| TopVal::Expr(expr.clone()))),
            ExprKind::Block { params, body } => Ok(TopVal::Closure {
                params: Arc::from(params.as_slice()),
                body: Arc::from(body.as_slice()),
                env: Arc::new(self.vars.clone()),
            }),
            ExprKind::Event(entries) => {
                let mut map = HashMap::with_capacity(entries.len());
                for (k, v_expr) in entries {
                    map.insert(k.clone(), self.eval_top_value(v_expr)?);
                }
                Ok(TopVal::Event(map))
            }
            ExprKind::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                let mut weight = 1usize;
                for item in items {
                    let val = self.eval_top_value(item)?;
                    weight = weight.saturating_add(top_val_weight(&val));
                    if weight > MAX_EVAL_VALUES {
                        return Err(Diagnostic {
                            message: "supercollider: expression value limit exceeded".to_owned(),
                            offset: Some(expr.span.start),
                        });
                    }
                    out.push(val);
                }
                Ok(TopVal::Array(out))
            }
            ExprKind::SteppedRange { start, second, end } => {
                let a = self.eval_top_value(start)?.as_num().unwrap_or(0.0);
                let b = self.eval_top_value(second)?.as_num().unwrap_or(a + 1.0);
                let c = self.eval_top_value(end)?.as_num().unwrap_or(b);
                let step = b - a;
                let mut out = Vec::new();
                if step.abs() > 1e-12 && a.is_finite() && b.is_finite() && c.is_finite() {
                    let mut cur = a;
                    while out.len() < 512
                        && ((step > 0.0 && cur <= c + 1e-9) || (step < 0.0 && cur >= c - 1e-9))
                    {
                        out.push(TopVal::Num(cur));
                        cur += step;
                    }
                }
                Ok(TopVal::Array(out))
            }
            ExprKind::ListComp { body, clauses } => {
                let mut out = Vec::new();
                self.eval_list_comp_top(body, clauses, 0, &mut out, expr.span)?;
                Ok(TopVal::Array(out))
            }
            ExprKind::Group(stmts) if stmts.len() == 1 => match &stmts[0] {
                Stmt::Expr(inner) => self.eval_top_value(inner),
                _ => Ok(TopVal::Expr(expr.clone())),
            },
            ExprKind::Unary {
                op: UnaryOp::Neg,
                expr: inner,
            } => {
                if let Some(n) = self.eval_top_value(inner)?.as_num() {
                    Ok(TopVal::Num(-n))
                } else {
                    Ok(TopVal::Expr(expr.clone()))
                }
            }
            ExprKind::Binary { op, left, right } => {
                let l = self.eval_top_value(left)?;
                let r = self.eval_top_value(right)?;
                let stream_op = match op {
                    BinOp::Add => Some(StreamBinOp::Add),
                    BinOp::Sub => Some(StreamBinOp::Sub),
                    BinOp::Mul => Some(StreamBinOp::Mul),
                    BinOp::Div => Some(StreamBinOp::Div),
                    BinOp::Mod => Some(StreamBinOp::Mod),
                    BinOp::Pow => Some(StreamBinOp::Pow),
                    _ => None,
                };
                if let Some(pat_op) = stream_op
                    && matches!(
                        (&l, &r),
                        (TopVal::ValueStream(_), _) | (_, TopVal::ValueStream(_))
                    )
                {
                    let ls = match l {
                        TopVal::ValueStream(vs) => *vs,
                        other => ValueStream::Const(top_val_to_pat_val(other)),
                    };
                    let rs = match r {
                        TopVal::ValueStream(vs) => *vs,
                        other => ValueStream::Const(top_val_to_pat_val(other)),
                    };
                    return Ok(TopVal::ValueStream(Box::new(ValueStream::Binary {
                        op: pat_op,
                        left: Box::new(ls),
                        right: Box::new(rs),
                    })));
                }
                eval_top_binary(*op, l, r, expr)
            }
            ExprKind::AdverbBinary {
                op,
                adverb,
                left,
                right,
            } => {
                let l = self.eval_top_value(left)?;
                let r = self.eval_top_value(right)?;
                if *adverb == 't' || *adverb == 'x' {
                    let l_items = match l {
                        TopVal::Array(xs) => xs,
                        other => vec![other],
                    };
                    let r_items = match r {
                        TopVal::Array(xs) => xs,
                        other => vec![other],
                    };
                    let l_weight = l_items.iter().map(top_val_weight).max().unwrap_or(1);
                    let r_weight = r_items.iter().map(top_val_weight).max().unwrap_or(1);
                    Self::ensure_weight(
                        l_weight.max(r_weight),
                        l_items.len().saturating_mul(r_items.len()),
                        expr.span,
                    )?;
                    let mut out = Vec::new();
                    for a in &l_items {
                        if *adverb == 't' {
                            let mut row = Vec::with_capacity(r_items.len());
                            for b in &r_items {
                                row.push(eval_top_binary(*op, a.clone(), b.clone(), expr)?);
                            }
                            out.push(TopVal::Array(row));
                        } else {
                            for b in &r_items {
                                out.push(eval_top_binary(*op, a.clone(), b.clone(), expr)?);
                            }
                        }
                    }
                    return Ok(TopVal::Array(out));
                }
                eval_top_binary(*op, l, r, expr)
            }
            ExprKind::Call { callee, args } => self.eval_top_call(callee, args, expr.span),
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => {
                if matches!(method.as_str(), "value" | "valueArray") {
                    self.eval_value_method(receiver, args, expr)
                } else {
                    self.eval_top_method_value(receiver, method, args, expr)
                }
            }
            ExprKind::Index { receiver, index } => {
                let recv = self.eval_top_value(receiver)?;
                let idx_val = self.eval_top_value(index)?;
                match recv {
                    TopVal::Array(items) => match idx_val {
                        TopVal::Array(indices) => {
                            let mut out = Vec::with_capacity(indices.len());
                            for iv in indices {
                                if let Some(n) = iv.as_num() {
                                    let i = n.floor() as isize;
                                    if i >= 0 && (i as usize) < items.len() {
                                        out.push(items[i as usize].clone());
                                    }
                                }
                            }
                            Ok(TopVal::Array(out))
                        }
                        other => {
                            let idx = other.as_num().unwrap_or(0.0).max(0.0) as usize;
                            Ok(items.get(idx).cloned().unwrap_or(TopVal::Nil))
                        }
                    },
                    TopVal::Event(map) => {
                        if let Some(key) = self.eval_sym_or_str(index) {
                            Ok(map.get(&key).cloned().unwrap_or(TopVal::Nil))
                        } else {
                            Ok(TopVal::Nil)
                        }
                    }
                    _ => Ok(TopVal::Nil),
                }
            }
            _ => Ok(TopVal::Expr(expr.clone())),
        }
    }

    pub(super) fn eval_list_comp_top(
        &mut self,
        body: &Expr,
        clauses: &[CompClause],
        idx: usize,
        out: &mut Vec<TopVal>,
        span: Span,
    ) -> Result<(), Diagnostic> {
        if out.len() >= 256 {
            return Ok(());
        }
        let Some(clause) = clauses.get(idx) else {
            self.bump_step(span)?;
            out.push(self.eval_top_value(body)?);
            return Ok(());
        };
        match clause {
            CompClause::Bind { name, iter } => {
                let items = match self.eval_top_value(iter)? {
                    TopVal::Array(items) => items,
                    other => vec![other],
                };
                for item in items.into_iter().take(64) {
                    if out.len() >= 256 {
                        break;
                    }
                    let saved = self.vars.insert(name.clone(), item);
                    let res = self.eval_list_comp_top(body, clauses, idx + 1, out, span);
                    match saved {
                        Some(prev) => {
                            self.vars.insert(name.clone(), prev);
                        }
                        None => {
                            self.vars.remove(name);
                        }
                    }
                    res?;
                }
                Ok(())
            }
            CompClause::Guard(cond) => {
                if self.eval_top_value(cond)?.as_bool() {
                    self.eval_list_comp_top(body, clauses, idx + 1, out, span)?;
                }
                Ok(())
            }
            CompClause::Let { name, value } => {
                let v = self.eval_top_value(value)?;
                let saved = self.vars.insert(name.clone(), v);
                let res = self.eval_list_comp_top(body, clauses, idx + 1, out, span);
                match saved {
                    Some(prev) => {
                        self.vars.insert(name.clone(), prev);
                    }
                    None => {
                        self.vars.remove(name);
                    }
                }
                res
            }
        }
    }

    /// Fast, small-frame dispatcher for `.value` / `.valueArray` so recursive
    /// closure calls do not push the large `eval_top_method_value` frame per level.
    #[inline(never)]
    fn eval_value_method(
        &mut self,
        receiver: &Expr,
        args: &[Arg],
        orig: &Expr,
    ) -> Result<TopVal, Diagnostic> {
        let recv_val = self.eval_top_value(receiver)?;
        match recv_val {
            TopVal::Expr(expr) => {
                if let ExprKind::Block { params, body } = &expr.kind {
                    let mut bound = Vec::with_capacity(args.len());
                    for a in args {
                        bound.push(self.eval_top_value(&a.value)?);
                    }
                    self.call_block(params, body, bound, orig.span)
                } else {
                    self.eval_top_value(&expr)
                }
            }
            TopVal::Closure { params, body, env } => {
                let mut bound = Vec::with_capacity(args.len());
                for a in args {
                    bound.push(self.eval_top_value(&a.value)?);
                }
                let mut injected: Vec<String> = Vec::new();
                for (k, v) in env.iter() {
                    if !self.vars.contains_key(k) {
                        self.vars.insert(k.clone(), v.clone());
                        injected.push(k.clone());
                    }
                }
                let res = self.call_block(&params, &body, bound, orig.span);
                for k in injected {
                    self.vars.remove(&k);
                }
                res
            }
            _ => Ok(TopVal::Expr(orig.clone())),
        }
    }

    /// Run a block with positional parameter bindings, guarding recursion depth and
    /// restoring only the bound parameters on every exit path (including errors).
    pub(super) fn call_block(
        &mut self,
        params: &[Param],
        body: &[Stmt],
        bound_args: Vec<TopVal>,
        span: Span,
    ) -> Result<TopVal, Diagnostic> {
        if self.call_depth >= MAX_CALL_DEPTH {
            return Err(Diagnostic {
                message: "supercollider: call depth limit exceeded".to_owned(),
                offset: Some(span.start),
            });
        }
        self.call_depth += 1;
        let mut saved: Vec<(String, Option<TopVal>)> = Vec::with_capacity(params.len());
        let mut bind_err: Option<Diagnostic> = None;
        for (i, p) in params.iter().enumerate() {
            let val = if let Some(v) = bound_args.get(i) {
                v.clone()
            } else if let Some(def) = &p.default {
                match self.eval_top_value(def) {
                    Ok(v) => v,
                    Err(err) => {
                        bind_err = Some(err);
                        break;
                    }
                }
            } else {
                TopVal::Nil
            };
            saved.push((p.name.clone(), self.vars.insert(p.name.clone(), val)));
        }
        let res = match bind_err {
            Some(err) => Err(err),
            None => self.eval_block_stmts_in_scope(body),
        };
        for (name, prev) in saved.into_iter().rev() {
            match prev {
                Some(v) => {
                    self.vars.insert(name, v);
                }
                None => {
                    self.vars.remove(&name);
                }
            }
        }
        self.call_depth -= 1;
        res
    }

    pub(super) fn eval_collection_callback(
        &mut self,
        cb_expr: &Expr,
        item: TopVal,
        idx: usize,
    ) -> Result<TopVal, Diagnostic> {
        let ExprKind::Block { params, body } = &cb_expr.kind else {
            // Partial application expression like `_.midicps`, `_.digit`, or `_ * 2`
            let saved = self.vars.insert("_".to_owned(), item);
            let res = self.eval_top_value(cb_expr);
            match saved {
                Some(prev) => {
                    self.vars.insert("_".to_owned(), prev);
                }
                None => {
                    self.vars.remove("_");
                }
            }
            return res;
        };
        self.call_block(
            params,
            body,
            vec![item, TopVal::Num(idx as f64)],
            cb_expr.span,
        )
    }

    pub(super) fn eval_inject_callback(
        &mut self,
        cb_expr: &Expr,
        acc: TopVal,
        item: TopVal,
    ) -> Result<TopVal, Diagnostic> {
        let ExprKind::Block { params, body } = &cb_expr.kind else {
            return Ok(acc);
        };
        self.call_block(params, body, vec![acc, item], cb_expr.span)
    }

    pub(super) fn eval_block_or_value(&mut self, expr: &Expr) -> Result<TopVal, Diagnostic> {
        let ExprKind::Block { body, .. } = &expr.kind else {
            return self.eval_top_value(expr);
        };
        self.eval_block_stmts_in_scope(body)
    }

    pub(super) fn eval_block_stmts_in_scope(
        &mut self,
        body: &[Stmt],
    ) -> Result<TopVal, Diagnostic> {
        let mut last = TopVal::Nil;
        for (i, s) in body.iter().enumerate() {
            let is_last = i + 1 == body.len();
            if !is_last {
                self.eval_top_stmt(s)?;
                continue;
            }
            match s {
                Stmt::VarDecl { .. } => {
                    self.eval_top_stmt(s)?;
                    last = TopVal::Nil;
                }
                Stmt::Expr(e) => match &e.kind {
                    ExprKind::Assign { .. }
                    | ExprKind::Binary {
                        op: BinOp::ProxyChain,
                        ..
                    } => {
                        self.eval_top_expr(e)?;
                        last = TopVal::Nil;
                    }
                    ExprKind::MethodCall { method, .. }
                        if matches!(
                            method.as_str(),
                            "play"
                                | "add"
                                | "store"
                                | "load"
                                | "stop"
                                | "clear"
                                | "set"
                                | "xset"
                                | "free"
                                | "release"
                                | "fork"
                                | "do"
                        ) =>
                    {
                        self.eval_top_expr(e)?;
                        last = TopVal::Nil;
                    }
                    _ => {
                        last = self.eval_top_value(e)?;
                    }
                },
            }
        }
        Ok(last)
    }

    pub(super) fn exec_block_as_stmts(&mut self, expr: &Expr) -> Result<(), Diagnostic> {
        let ExprKind::Block { body, .. } = &expr.kind else {
            let _ = self.eval_top_value(expr)?;
            return Ok(());
        };
        for s in body {
            self.eval_top_stmt(s)?;
        }
        Ok(())
    }

    pub(super) fn exec_top_callback(
        &mut self,
        cb_expr: &Expr,
        item: TopVal,
        idx: usize,
    ) -> Result<(), Diagnostic> {
        let ExprKind::Block { params, body } = &cb_expr.kind else {
            return Ok(());
        };
        let _ = self.call_block(
            params,
            body,
            vec![item, TopVal::Num(idx as f64)],
            cb_expr.span,
        )?;
        Ok(())
    }
}
