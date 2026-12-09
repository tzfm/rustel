use super::*;

impl ProgramCompiler {
    pub(super) fn compile_pfunc(&mut self, expr: &Expr) -> Result<PatFn, Diagnostic> {
        let ExprKind::Block { params, body } = &expr.kind else {
            return self.expr_to_pat_fn(expr, "ev");
        };
        let ev_param = params.first().map(|p| p.name.as_str()).unwrap_or("ev");
        if body.is_empty() {
            return Ok(Arc::new(|_, _| PatVal::Num(0.0)));
        }
        let saved_locals = std::mem::take(&mut self.pfunc_locals);
        let result = (|| -> Result<PatFn, Diagnostic> {
            let mut last_fn: Option<PatFn> = None;
            for (i, stmt) in body.iter().enumerate() {
                let is_last = i + 1 == body.len();
                match stmt {
                    Stmt::VarDecl { bindings, .. } => {
                        for (name, init) in bindings {
                            let f = match init {
                                Some(init_expr) => self.expr_to_pat_fn(init_expr, ev_param)?,
                                None => const_pat_fn(0.0),
                            };
                            self.pfunc_locals.insert(name.clone(), f);
                        }
                        if is_last {
                            last_fn = Some(Arc::new(|_, _| PatVal::Num(0.0)));
                        }
                    }
                    Stmt::Expr(e) => {
                        let f = self.expr_to_pat_fn(e, ev_param)?;
                        if is_last {
                            last_fn = Some(f);
                        }
                    }
                }
            }
            Ok(last_fn.unwrap_or_else(|| Arc::new(|_, _| PatVal::Num(0.0))))
        })();
        self.pfunc_locals = saved_locals;
        result
    }

    pub(super) fn expr_to_pat_fn(
        &mut self,
        expr: &Expr,
        ev_param: &str,
    ) -> Result<PatFn, Diagnostic> {
        match &expr.kind {
            ExprKind::Number(n) => {
                let val = *n;
                Ok(Arc::new(move |_, _| PatVal::Num(val)))
            }
            ExprKind::Bool(b) => {
                let val = if *b { 1.0 } else { 0.0 };
                Ok(Arc::new(move |_, _| PatVal::Num(val)))
            }
            ExprKind::Nil => Ok(Arc::new(|_, _| PatVal::Rest(0.25))),
            ExprKind::Inf => Ok(Arc::new(|_, _| PatVal::Num(f64::INFINITY))),
            ExprKind::Symbol(s) | ExprKind::String(s) => {
                let val = if s == "rest" {
                    PatVal::Rest(0.25)
                } else {
                    PatVal::Sym(s.clone())
                };
                Ok(Arc::new(move |_, _| val.clone()))
            }
            // Direct reference to piped parameter (`Pfuncn({ |x| x * 2 }) <> Pkey(\dur)`)
            ExprKind::Ident(name) if name == ev_param => Ok(Arc::new(|_, input| {
                input.cloned().unwrap_or(PatVal::Num(0.0))
            })),
            ExprKind::Ident(name) => {
                if let Some(local_fn) = self.pfunc_locals.get(name) {
                    Ok(Arc::clone(local_fn))
                } else if let Some(v) = self.vars.get(name).cloned() {
                    let pv = top_val_to_pat_val(v);
                    Ok(Arc::new(move |_, _| pv.clone()))
                } else {
                    Err(Diagnostic {
                        message: format!("supercollider: undefined identifier '{name}' in Pfunc"),
                        offset: Some(expr.span.start),
                    })
                }
            }
            ExprKind::EnvVar(name) => {
                let pv = self
                    .env_vars
                    .get(name)
                    .cloned()
                    .map(top_val_to_pat_val)
                    .unwrap_or(PatVal::Num(0.0));
                Ok(Arc::new(move |_, _| pv.clone()))
            }
            // `ev[\degree]` or `ev.at(\degree)`
            ExprKind::Index { receiver, index } if ident_name(receiver) == Some(ev_param) => {
                let key = self
                    .eval_sym_or_str(index)
                    .unwrap_or_else(|| "degree".to_owned());
                Ok(Arc::new(move |ev, _| {
                    ev.get(&key).cloned().unwrap_or(PatVal::Num(0.0))
                }))
            }
            ExprKind::Index { .. } => {
                let val = self.eval_top_value(expr)?;
                let pv = top_val_to_pat_val(val);
                Ok(Arc::new(move |_, _| pv.clone()))
            }
            ExprKind::Array(items) => {
                let mut fns = Vec::with_capacity(items.len());
                for item in items {
                    fns.push(self.expr_to_pat_fn(item, ev_param)?);
                }
                Ok(Arc::new(move |ev, input| {
                    PatVal::Array(fns.iter().map(|f| f(ev, input)).collect())
                }))
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => {
                if ident_name(receiver) == Some(ev_param) {
                    let key = if method == "at" {
                        args.first()
                            .and_then(|a| self.eval_sym_or_str(&a.value))
                            .unwrap_or_else(|| "degree".to_owned())
                    } else {
                        method.clone()
                    };
                    return Ok(Arc::new(move |ev, input| {
                        ev.get(&key)
                            .cloned()
                            .or_else(|| input.cloned())
                            .unwrap_or(PatVal::Num(0.0))
                    }));
                }
                if method == "if" {
                    let cond = self.expr_to_pat_fn(receiver, ev_param)?;
                    let then_fn: PatFn = match args.first() {
                        Some(a) => self.expr_to_pat_fn(&a.value, ev_param)?,
                        None => const_pat_fn(0.0),
                    };
                    let else_fn: PatFn = match args.get(1) {
                        Some(a) => self.expr_to_pat_fn(&a.value, ev_param)?,
                        None => const_pat_fn(0.0),
                    };
                    return Ok(Arc::new(move |ev, input| {
                        if cond(ev, input).as_f64().unwrap_or(0.0) != 0.0 {
                            then_fn(ev, input)
                        } else {
                            else_fn(ev, input)
                        }
                    }));
                }
                if method == "choose"
                    && let Ok(TopVal::Array(items)) = self.eval_top_value(receiver)
                    && !items.is_empty()
                {
                    let choices: Vec<PatVal> = items.into_iter().map(top_val_to_pat_val).collect();
                    let state = Arc::new(std::sync::atomic::AtomicU64::new(
                        self.pat_rng.next_u64().max(1),
                    ));
                    return Ok(Arc::new(move |_, _| {
                        let mut x = state.load(std::sync::atomic::Ordering::Relaxed);
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        state.store(x.max(1), std::sync::atomic::Ordering::Relaxed);
                        choices[(x as usize) % choices.len()].clone()
                    }));
                }
                if matches!(
                    method.as_str(),
                    "rand" | "rand2" | "linrand" | "bilinrand" | "sum3rand"
                ) {
                    let bound_fn = self.expr_to_pat_fn(receiver, ev_param)?;
                    let mode = method.clone();
                    let state = Arc::new(std::sync::atomic::AtomicU64::new(
                        self.pat_rng.next_u64().max(1),
                    ));
                    return Ok(Arc::new(move |ev, input| {
                        let bound = bound_fn(ev, input).as_f64().unwrap_or(1.0);
                        let next_u = || -> f64 {
                            let mut x = state.load(std::sync::atomic::Ordering::Relaxed);
                            x ^= x << 13;
                            x ^= x >> 7;
                            x ^= x << 17;
                            state.store(x.max(1), std::sync::atomic::Ordering::Relaxed);
                            (x >> 11) as f64 / ((1u64 << 53) as f64)
                        };
                        let val = match mode.as_str() {
                            "rand2" => (next_u() * 2.0 - 1.0) * bound,
                            "linrand" => next_u().min(next_u()) * bound,
                            "bilinrand" => (next_u() - next_u()) * bound,
                            "sum3rand" => ((next_u() + next_u() + next_u()) / 1.5 - 1.0) * bound,
                            _ => next_u() * bound,
                        };
                        PatVal::Num(val)
                    }));
                }
                if method == "rrand" || method == "exprand" {
                    let lo_fn = self.expr_to_pat_fn(receiver, ev_param)?;
                    let hi_fn: PatFn = match args.first() {
                        Some(a) => self.expr_to_pat_fn(&a.value, ev_param)?,
                        None => const_pat_fn(1.0),
                    };
                    let is_exp = method == "exprand";
                    let state = Arc::new(std::sync::atomic::AtomicU64::new(
                        self.pat_rng.next_u64().max(1),
                    ));
                    return Ok(Arc::new(move |ev, input| {
                        let lo = lo_fn(ev, input).as_f64().unwrap_or(0.0);
                        let hi = hi_fn(ev, input).as_f64().unwrap_or(1.0);
                        let mut x = state.load(std::sync::atomic::Ordering::Relaxed);
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        state.store(x.max(1), std::sync::atomic::Ordering::Relaxed);
                        let u = (x >> 11) as f64 / ((1u64 << 53) as f64);
                        let val = if is_exp && lo > 0.0 && hi > 0.0 {
                            lo * libm::pow(hi / lo, u)
                        } else {
                            lo + (hi - lo) * u
                        };
                        PatVal::Num(val)
                    }));
                }
                if method == "coin" {
                    let p_fn = self.expr_to_pat_fn(receiver, ev_param)?;
                    let state = Arc::new(std::sync::atomic::AtomicU64::new(
                        self.pat_rng.next_u64().max(1),
                    ));
                    return Ok(Arc::new(move |ev, input| {
                        let p = p_fn(ev, input).as_f64().unwrap_or(0.5);
                        let mut x = state.load(std::sync::atomic::Ordering::Relaxed);
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        state.store(x.max(1), std::sync::atomic::Ordering::Relaxed);
                        let u = (x >> 11) as f64 / ((1u64 << 53) as f64);
                        PatVal::Num(if u < p { 1.0 } else { 0.0 })
                    }));
                }
                if matches!(method.as_str(), "postln" | "post") {
                    return self.expr_to_pat_fn(receiver, ev_param);
                }
                if matches!(method.as_str(), "linlin" | "linexp" | "explin" | "expexp") {
                    let inner = self.expr_to_pat_fn(receiver, ev_param)?;
                    let src_exp = method == "explin" || method == "expexp";
                    let dst_exp = method == "linexp" || method == "expexp";
                    let sl = args
                        .first()
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(if src_exp { 0.01 } else { 0.0 });
                    let sh = args
                        .get(1)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(1.0);
                    let dl = args
                        .get(2)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(if dst_exp { 1.0 } else { 0.0 });
                    let dh = args
                        .get(3)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(if dst_exp { 2.0 } else { 1.0 });
                    return Ok(Arc::new(move |ev, input| {
                        let x = inner(ev, input).as_f64().unwrap_or(0.0);
                        let norm = if src_exp && sl > 0.0 && sh > 0.0 && x > 0.0 {
                            let d = (sh / sl).ln();
                            if d.abs() > 1e-12 {
                                ((x / sl).ln() / d).clamp(0.0, 1.0)
                            } else {
                                0.0
                            }
                        } else {
                            let span = sh - sl;
                            if span.abs() > 1e-12 {
                                ((x - sl) / span).clamp(0.0, 1.0)
                            } else {
                                0.0
                            }
                        };
                        let y = if dst_exp && dl > 0.0 && dh > 0.0 {
                            dl * libm::pow(dh / dl, norm)
                        } else {
                            dl + norm * (dh - dl)
                        };
                        PatVal::Num(y)
                    }));
                }
                if matches!(
                    method.as_str(),
                    "min" | "max" | "gcd" | "lcm" | "div" | "and" | "or"
                ) {
                    let lhs = self.expr_to_pat_fn(receiver, ev_param)?;
                    let rhs: PatFn = match args.first() {
                        Some(a) => self.expr_to_pat_fn(&a.value, ev_param)?,
                        None => const_pat_fn(0.0),
                    };
                    let m = method.clone();
                    return Ok(Arc::new(move |ev, input| {
                        let a = lhs(ev, input).as_f64().unwrap_or(0.0);
                        let b = rhs(ev, input).as_f64().unwrap_or(0.0);
                        let y = match m.as_str() {
                            "min" => a.min(b),
                            "max" => a.max(b),
                            "and" => f64::from(a != 0.0 && b != 0.0),
                            "or" => f64::from(a != 0.0 || b != 0.0),
                            "div" => {
                                let int_arg = |v: f64| -> i64 {
                                    if v.is_finite() {
                                        v.round().clamp(
                                            -9_007_199_254_740_992.0,
                                            9_007_199_254_740_992.0,
                                        ) as i64
                                    } else {
                                        0
                                    }
                                };
                                int_arg(a).checked_div_euclid(int_arg(b)).unwrap_or(0) as f64
                            }
                            _ => {
                                let int_arg = |v: f64| -> i64 {
                                    if v.is_finite() {
                                        v.round().clamp(
                                            -9_007_199_254_740_992.0,
                                            9_007_199_254_740_992.0,
                                        ) as i64
                                    } else {
                                        0
                                    }
                                };
                                let ua = int_arg(a).unsigned_abs();
                                let ub = int_arg(b).unsigned_abs();
                                let (mut x, mut yv) = (ua, ub);
                                while yv != 0 {
                                    let t = x % yv;
                                    x = yv;
                                    yv = t;
                                }
                                let g = x.max(1);
                                if m == "lcm" {
                                    (ua / g).saturating_mul(ub) as f64
                                } else {
                                    g as f64
                                }
                            }
                        };
                        PatVal::Num(y)
                    }));
                }
                if matches!(method.as_str(), "clip" | "wrap" | "fold") {
                    let inner = self.expr_to_pat_fn(receiver, ev_param)?;
                    let lo = args
                        .first()
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(0.0);
                    let hi = args
                        .get(1)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(1.0);
                    let (a, b) = (lo.min(hi), lo.max(hi));
                    let m = method.clone();
                    return Ok(Arc::new(move |ev, input| {
                        let x = inner(ev, input).as_f64().unwrap_or(0.0);
                        let range = b - a;
                        let y = match m.as_str() {
                            "wrap" if range > 1e-12 => a + (x - a).rem_euclid(range),
                            "fold" if range > 1e-12 => {
                                let p = (x - a).rem_euclid(2.0 * range);
                                if p <= range { a + p } else { b - (p - range) }
                            }
                            _ => {
                                if a.is_nan() || b.is_nan() {
                                    x
                                } else {
                                    x.max(a).min(b)
                                }
                            }
                        };
                        PatVal::Num(y)
                    }));
                }
                if matches!(
                    method.as_str(),
                    "midicps"
                        | "cpsmidi"
                        | "midiratio"
                        | "ratiomidi"
                        | "dbamp"
                        | "ampdb"
                        | "cpsoct"
                        | "octcps"
                        | "abs"
                        | "neg"
                        | "round"
                        | "floor"
                        | "ceil"
                        | "frac"
                        | "trunc"
                        | "squared"
                        | "cubed"
                        | "sqrt"
                        | "sin"
                        | "cos"
                        | "tan"
                        | "tanh"
                        | "exp"
                        | "log"
                        | "log2"
                        | "log10"
                        | "reciprocal"
                        | "sign"
                        | "asFloat"
                        | "asInteger"
                        | "softclip"
                        | "distort"
                ) {
                    let inner = self.expr_to_pat_fn(receiver, ev_param)?;
                    let m = method.clone();
                    return Ok(Arc::new(move |ev, input| {
                        let x = inner(ev, input).as_f64().unwrap_or(0.0);
                        let y = match m.as_str() {
                            "midicps" => 440.0 * libm::pow(2.0, (x - 69.0) / 12.0),
                            "cpsmidi" => 69.0 + 12.0 * (x.max(1e-6) / 440.0).log2(),
                            "midiratio" => libm::pow(2.0, x / 12.0),
                            "ratiomidi" => 12.0 * x.max(1e-6).log2(),
                            "dbamp" => libm::pow(10.0, x / 20.0),
                            "ampdb" => 20.0 * x.max(1e-6).log10(),
                            "cpsoct" => (x.max(1e-6) / 440.0).log2() + 4.75,
                            "octcps" => 440.0 * libm::pow(2.0, x - 4.75),
                            "abs" => x.abs(),
                            "neg" => -x,
                            "round" => x.round(),
                            "floor" => x.floor(),
                            "ceil" => x.ceil(),
                            "frac" => x.fract(),
                            "trunc" | "asInteger" => x.trunc(),
                            "squared" => x * x,
                            "cubed" => x * x * x,
                            "sqrt" => x.max(0.0).sqrt(),
                            "sin" => x.sin(),
                            "cos" => x.cos(),
                            "tan" => x.tan(),
                            "tanh" => x.tanh(),
                            "exp" => x.exp(),
                            "log" => x.max(1e-12).ln(),
                            "log2" => x.max(1e-12).log2(),
                            "log10" => x.max(1e-12).log10(),
                            "reciprocal" => {
                                if x.abs() > 1e-12 {
                                    1.0 / x
                                } else {
                                    0.0
                                }
                            }
                            "sign" => {
                                if x > 0.0 {
                                    1.0
                                } else if x < 0.0 {
                                    -1.0
                                } else {
                                    0.0
                                }
                            }
                            "softclip" => {
                                let ax = x.abs();
                                if ax <= 0.5 {
                                    x
                                } else {
                                    (ax - 0.25) / ax * x.signum()
                                }
                            }
                            "distort" => x / (1.0 + x.abs()),
                            _ => x,
                        };
                        PatVal::Num(y)
                    }));
                }
                // Static collection/class method calls (e.g. `[0, 2, 4].at(0)`, `Scale.minor`)
                let val = self.eval_top_value(expr)?;
                if !matches!(val, TopVal::Expr(_)) {
                    let pv = top_val_to_pat_val(val);
                    return Ok(Arc::new(move |_, _| pv.clone()));
                }
                Err(Diagnostic {
                    message: format!("supercollider: unknown method '{method}' in Pfunc"),
                    offset: Some(expr.span.start),
                })
            }
            ExprKind::Call { callee, args }
                if matches!(ident_name(callee), Some("rrand" | "exprand")) =>
            {
                let lo_fn: PatFn = match args.first() {
                    Some(a) => self.expr_to_pat_fn(&a.value, ev_param)?,
                    None => const_pat_fn(0.0),
                };
                let hi_fn: PatFn = match args.get(1) {
                    Some(a) => self.expr_to_pat_fn(&a.value, ev_param)?,
                    None => const_pat_fn(1.0),
                };
                let is_exp = ident_name(callee) == Some("exprand");
                let state = Arc::new(std::sync::atomic::AtomicU64::new(
                    self.pat_rng.next_u64().max(1),
                ));
                Ok(Arc::new(move |ev, input| {
                    let lo = lo_fn(ev, input).as_f64().unwrap_or(0.0);
                    let hi = hi_fn(ev, input).as_f64().unwrap_or(1.0);
                    let mut x = state.load(std::sync::atomic::Ordering::Relaxed);
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    state.store(x.max(1), std::sync::atomic::Ordering::Relaxed);
                    let u = (x >> 11) as f64 / ((1u64 << 53) as f64);
                    let val = if is_exp && lo > 0.0 && hi > 0.0 {
                        lo * libm::pow(hi / lo, u)
                    } else {
                        lo + (hi - lo) * u
                    };
                    PatVal::Num(val)
                }))
            }
            ExprKind::Call { callee, args } if ident_name(callee) == Some("if") => {
                let cond: PatFn = match args.first() {
                    Some(a) => self.expr_to_pat_fn(&a.value, ev_param)?,
                    None => const_pat_fn(0.0),
                };
                let then_fn: PatFn = match args.get(1) {
                    Some(a) => self.expr_to_pat_fn(&a.value, ev_param)?,
                    None => const_pat_fn(0.0),
                };
                let else_fn: PatFn = match args.get(2) {
                    Some(a) => self.expr_to_pat_fn(&a.value, ev_param)?,
                    None => const_pat_fn(0.0),
                };
                Ok(Arc::new(move |ev, input| {
                    if cond(ev, input).as_f64().unwrap_or(0.0) != 0.0 {
                        then_fn(ev, input)
                    } else {
                        else_fn(ev, input)
                    }
                }))
            }
            ExprKind::Call { callee, args } if ident_name(callee) == Some("Rest") => {
                let d = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.25);
                Ok(Arc::new(move |_, _| PatVal::Rest(d)))
            }
            ExprKind::Call { callee, .. } => {
                let name = ident_name(callee).unwrap_or("?");
                if matches!(
                    name,
                    "linrand"
                        | "bilinrand"
                        | "sum3rand"
                        | "rand"
                        | "rand2"
                        | "switch"
                        | "case"
                        | "Array"
                        | "Scale"
                        | "Tuning"
                        | "Env"
                        | "postln"
                        | "post"
                        | "postf"
                ) || self.vars.contains_key(name)
                {
                    let val = self.eval_top_value(expr)?;
                    let pv = top_val_to_pat_val(val);
                    return Ok(Arc::new(move |_, _| pv.clone()));
                }
                Err(Diagnostic {
                    message: format!("supercollider: unknown function '{name}' in Pfunc"),
                    offset: Some(expr.span.start),
                })
            }
            ExprKind::Block { body, .. } => {
                let mut last = None;
                for stmt in body {
                    if let Stmt::Expr(e) = stmt {
                        last = Some(self.expr_to_pat_fn(e, ev_param)?);
                    }
                }
                Ok(last.unwrap_or_else(|| Arc::new(|_, _| PatVal::Num(0.0))))
            }
            ExprKind::Binary { op, left, right } => {
                let l = self.expr_to_pat_fn(left, ev_param)?;
                let r = self.expr_to_pat_fn(right, ev_param)?;
                let bop = *op;
                Ok(Arc::new(move |ev, input| {
                    let a = l(ev, input).as_f64().unwrap_or(0.0);
                    let b = r(ev, input).as_f64().unwrap_or(0.0);
                    let y = match bop {
                        BinOp::Add => a + b,
                        BinOp::Sub => a - b,
                        BinOp::Mul => a * b,
                        BinOp::Div if b.abs() > 1e-12 => a / b,
                        BinOp::Mod if b.abs() > 1e-12 => a.rem_euclid(b),
                        BinOp::Pow => libm::pow(a, b),
                        BinOp::Lt => f64::from(a < b),
                        BinOp::Le => f64::from(a <= b),
                        BinOp::Gt => f64::from(a > b),
                        BinOp::Ge => f64::from(a >= b),
                        BinOp::Eq => f64::from((a - b).abs() < 1e-12),
                        BinOp::Neq => f64::from((a - b).abs() >= 1e-12),
                        BinOp::And => f64::from(a != 0.0 && b != 0.0),
                        BinOp::Or => f64::from(a != 0.0 || b != 0.0),
                        BinOp::BitAnd => ((a as i64) & (b as i64)) as f64,
                        BinOp::Shl => ((a as i64) << ((b as u32).min(31))) as f64,
                        BinOp::Shr => ((a as i64) >> ((b as u32).min(31))) as f64,
                        _ => a + b,
                    };
                    PatVal::Num(y)
                }))
            }
            ExprKind::Unary {
                op: UnaryOp::Neg,
                expr: inner,
            } => {
                let f = self.expr_to_pat_fn(inner, ev_param)?;
                Ok(Arc::new(move |ev, input| {
                    PatVal::Num(-f(ev, input).as_f64().unwrap_or(0.0))
                }))
            }
            ExprKind::Group(stmts) if stmts.len() == 1 => match &stmts[0] {
                Stmt::Expr(inner) => self.expr_to_pat_fn(inner, ev_param),
                _ => Ok(Arc::new(|_, _| PatVal::Num(0.0))),
            },
            _ => {
                let val = self.eval_top_value(expr)?;
                if matches!(val, TopVal::Expr(_)) {
                    return Err(Diagnostic {
                        message: "supercollider: unsupported expression in Pfunc".to_owned(),
                        offset: Some(expr.span.start),
                    });
                }
                let pv = top_val_to_pat_val(val);
                Ok(Arc::new(move |_, _| pv.clone()))
            }
        }
    }
}
