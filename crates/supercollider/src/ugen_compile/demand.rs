use super::*;

impl<'r> GraphBuilder<'r> {
    pub(super) fn extract_demand_spec(&mut self, expr: &Expr) -> DemandSpec {
        if let ExprKind::Ident(name) = &expr.kind
            && let Some(GraphVal::Demand(spec)) = self.locals.get(name)
        {
            return (**spec).clone();
        }
        // Support arithmetic and method transforms directly on Demand UGens:
        // e.g. `Dseq([0, 2, 4], inf) + 60`, `Diwhite(0, 1, inf) * 12`, `(Dseq(...) + 60).midicps`.
        if let ExprKind::Group(stmts) = &expr.kind
            && stmts.len() == 1
            && let Stmt::Expr(inner) = &stmts[0]
        {
            return self.extract_demand_spec(inner);
        }
        if let ExprKind::Binary { op, left, right } = &expr.kind {
            if let Some(c) = self.eval_const_num_in_graph(right) {
                let inner = Box::new(self.extract_demand_spec(left));
                match op {
                    BinOp::Add => {
                        return DemandSpec::Affine {
                            inner,
                            mul: 1.0,
                            add: c,
                        };
                    }
                    BinOp::Sub => {
                        return DemandSpec::Affine {
                            inner,
                            mul: 1.0,
                            add: -c,
                        };
                    }
                    BinOp::Mul => {
                        return DemandSpec::Affine {
                            inner,
                            mul: c,
                            add: 0.0,
                        };
                    }
                    BinOp::Div if c.abs() > 1e-12 => {
                        return DemandSpec::Affine {
                            inner,
                            mul: 1.0 / c,
                            add: 0.0,
                        };
                    }
                    _ => {}
                }
            } else if let Some(c) = self.eval_const_num_in_graph(left) {
                let inner = Box::new(self.extract_demand_spec(right));
                match op {
                    BinOp::Add => {
                        return DemandSpec::Affine {
                            inner,
                            mul: 1.0,
                            add: c,
                        };
                    }
                    BinOp::Sub => {
                        return DemandSpec::Affine {
                            inner,
                            mul: -1.0,
                            add: c,
                        };
                    }
                    BinOp::Mul => {
                        return DemandSpec::Affine {
                            inner,
                            mul: c,
                            add: 0.0,
                        };
                    }
                    _ => {}
                }
            }
        }
        if let ExprKind::MethodCall {
            receiver, method, ..
        } = &expr.kind
            && method != "new"
        {
            match method.as_str() {
                "midicps" => {
                    return DemandSpec::MidiCps(Box::new(self.extract_demand_spec(receiver)));
                }
                "midiratio" => {
                    return DemandSpec::MidiRatio(Box::new(self.extract_demand_spec(receiver)));
                }
                "dbamp" => {
                    return DemandSpec::DbAmp(Box::new(self.extract_demand_spec(receiver)));
                }
                "neg" => {
                    return DemandSpec::Affine {
                        inner: Box::new(self.extract_demand_spec(receiver)),
                        mul: -1.0,
                        add: 0.0,
                    };
                }
                _ => {}
            }
        }
        let (class, args) = match &expr.kind {
            ExprKind::Call { callee, args } => (ident_name(callee).unwrap_or(""), args.as_slice()),
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } if method == "new" => (ident_name(receiver).unwrap_or(""), args.as_slice()),
            _ => ("", &[][..]),
        };
        match class {
            "Dbufrd" => {
                let bufnum = args
                    .first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(0.0)
                    .max(0.0) as usize;
                let values: Vec<f64> = self
                    .server
                    .buffer_requests
                    .iter()
                    .find_map(|req| match req {
                        BufferRequest::Collection {
                            bufnum: id,
                            samples,
                            ..
                        } if *id == bufnum => Some(samples.iter().map(|&s| f64::from(s)).collect()),
                        _ => None,
                    })
                    .unwrap_or_else(|| vec![0.0]);
                if let Some(phase_arg) = args.get(1) {
                    let phase_spec = self.extract_demand_spec(&phase_arg.value);
                    let choices: Vec<DemandSpec> = values
                        .into_iter()
                        .map(|v| DemandSpec::Seq {
                            values: vec![v],
                            repeats: usize::MAX,
                        })
                        .collect();
                    DemandSpec::Switch {
                        index: Box::new(phase_spec),
                        choices,
                    }
                } else {
                    DemandSpec::Seq {
                        values,
                        repeats: usize::MAX,
                    }
                }
            }
            "Dseq" => {
                let values = args
                    .first()
                    .map(|a| self.extract_demand_array(&a.value))
                    .unwrap_or_else(|| vec![0.0]);
                let repeats = args
                    .get(1)
                    .map(|a| {
                        if matches!(a.value.kind, ExprKind::Inf) {
                            usize::MAX
                        } else {
                            self.eval_const_num_in_graph(&a.value)
                                .unwrap_or(1.0)
                                .clamp(1.0, 10_000.0) as usize
                        }
                    })
                    .unwrap_or(1);
                DemandSpec::Seq { values, repeats }
            }
            "Dser" => {
                let values = args
                    .first()
                    .map(|a| self.extract_demand_array(&a.value))
                    .unwrap_or_else(|| vec![0.0]);
                let length = args
                    .get(1)
                    .map(|a| {
                        if matches!(a.value.kind, ExprKind::Inf) {
                            usize::MAX
                        } else {
                            self.eval_const_num_in_graph(&a.value)
                                .unwrap_or(values.len() as f64)
                                .clamp(1.0, 10_000.0) as usize
                        }
                    })
                    .unwrap_or(values.len().max(1));
                DemandSpec::Ser { values, length }
            }
            "Dwrand" => {
                let values = args
                    .first()
                    .map(|a| self.extract_demand_array(&a.value))
                    .unwrap_or_else(|| vec![0.0]);
                let weights = args
                    .get(1)
                    .map(|a| self.extract_const_array(&a.value))
                    .unwrap_or_else(|| vec![1.0; values.len()]);
                let repeats = args
                    .get(2)
                    .map(|a| {
                        if matches!(a.value.kind, ExprKind::Inf) {
                            usize::MAX
                        } else {
                            self.eval_const_num_in_graph(&a.value)
                                .unwrap_or(1.0)
                                .clamp(1.0, 10_000.0) as usize
                        }
                    })
                    .unwrap_or(1);
                DemandSpec::Wrand {
                    values,
                    weights,
                    repeats,
                }
            }
            "Dibrown" => {
                let lo = args
                    .first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(0.0)
                    .round() as i64;
                let hi = args
                    .get(1)
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(12.0)
                    .round() as i64;
                let step = args
                    .get(2)
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(1.0)
                    .abs()
                    .round()
                    .max(1.0) as i64;
                let length = args
                    .get(3)
                    .map(|a| {
                        if matches!(a.value.kind, ExprKind::Inf) {
                            usize::MAX
                        } else {
                            self.eval_const_num_in_graph(&a.value)
                                .unwrap_or(8.0)
                                .clamp(1.0, 10_000.0) as usize
                        }
                    })
                    .unwrap_or(usize::MAX);
                DemandSpec::IBrown {
                    lo,
                    hi,
                    step,
                    length,
                }
            }
            "Dstutter" => {
                let n = args
                    .first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(2.0)
                    .clamp(1.0, 128.0) as usize;
                let inner = args
                    .get(1)
                    .map(|a| self.extract_demand_spec(&a.value))
                    .unwrap_or(DemandSpec::Seq {
                        values: vec![0.0],
                        repeats: usize::MAX,
                    });
                DemandSpec::Stutter {
                    n,
                    inner: Box::new(inner),
                }
            }
            "Dswitch" | "Dswitch1" => {
                let choices = args
                    .first()
                    .map(|a| match &a.value.kind {
                        ExprKind::Array(items) => items
                            .iter()
                            .map(|it| self.extract_demand_spec(it))
                            .collect(),
                        _ => vec![self.extract_demand_spec(&a.value)],
                    })
                    .unwrap_or_else(|| {
                        vec![DemandSpec::Seq {
                            values: vec![0.0],
                            repeats: usize::MAX,
                        }]
                    });
                let index = args
                    .get(1)
                    .map(|a| self.extract_demand_spec(&a.value))
                    .unwrap_or(DemandSpec::Seq {
                        values: vec![0.0],
                        repeats: usize::MAX,
                    });
                DemandSpec::Switch {
                    index: Box::new(index),
                    choices,
                }
            }
            "Dpoll" => args
                .first()
                .map(|a| self.extract_demand_spec(&a.value))
                .unwrap_or(DemandSpec::Seq {
                    values: vec![0.0],
                    repeats: usize::MAX,
                }),
            "Drand" => {
                let values = args
                    .first()
                    .map(|a| self.extract_demand_array(&a.value))
                    .unwrap_or_else(|| vec![0.0]);
                let repeats = args
                    .get(1)
                    .map(|a| {
                        if matches!(a.value.kind, ExprKind::Inf) {
                            usize::MAX
                        } else {
                            self.eval_const_num_in_graph(&a.value)
                                .unwrap_or(1.0)
                                .clamp(1.0, 10_000.0) as usize
                        }
                    })
                    .unwrap_or(1);
                DemandSpec::Rand { values, repeats }
            }
            "Dwhite" => {
                let lo = args
                    .first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(0.0);
                let hi = args
                    .get(1)
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(1.0);
                let length = args
                    .get(2)
                    .map(|a| {
                        if matches!(a.value.kind, ExprKind::Inf) {
                            usize::MAX
                        } else {
                            self.eval_const_num_in_graph(&a.value)
                                .unwrap_or(8.0)
                                .clamp(1.0, 10_000.0) as usize
                        }
                    })
                    .unwrap_or(usize::MAX);
                DemandSpec::White { lo, hi, length }
            }
            "Diwhite" => {
                let lo = args
                    .first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(0.0)
                    .round() as i64;
                let hi = args
                    .get(1)
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(1.0)
                    .round() as i64;
                let length = args
                    .get(2)
                    .map(|a| {
                        if matches!(a.value.kind, ExprKind::Inf) {
                            usize::MAX
                        } else {
                            self.eval_const_num_in_graph(&a.value)
                                .unwrap_or(8.0)
                                .clamp(1.0, 10_000.0) as usize
                        }
                    })
                    .unwrap_or(usize::MAX);
                DemandSpec::IWhite { lo, hi, length }
            }
            "Dbrown" => {
                let lo = args
                    .first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(0.0);
                let hi = args
                    .get(1)
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(1.0);
                let step = args
                    .get(2)
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(0.125)
                    .abs();
                let length = args
                    .get(3)
                    .map(|a| {
                        if matches!(a.value.kind, ExprKind::Inf) {
                            usize::MAX
                        } else {
                            self.eval_const_num_in_graph(&a.value)
                                .unwrap_or(8.0)
                                .clamp(1.0, 10_000.0) as usize
                        }
                    })
                    .unwrap_or(usize::MAX);
                DemandSpec::Brown {
                    lo,
                    hi,
                    step,
                    length,
                }
            }
            "Dxrand" => {
                let values = args
                    .first()
                    .map(|a| self.extract_const_array(&a.value))
                    .unwrap_or_else(|| vec![0.0]);
                let repeats = args
                    .get(1)
                    .map(|a| {
                        if matches!(a.value.kind, ExprKind::Inf) {
                            usize::MAX
                        } else {
                            self.eval_const_num_in_graph(&a.value)
                                .unwrap_or(1.0)
                                .clamp(1.0, 10_000.0) as usize
                        }
                    })
                    .unwrap_or(1);
                DemandSpec::Xrand { values, repeats }
            }
            "Dshuf" => {
                let mut values = args
                    .first()
                    .map(|a| self.extract_const_array(&a.value))
                    .unwrap_or_else(|| vec![0.0]);
                for i in (1..values.len()).rev() {
                    let j = (self.rng.next_u64() as usize) % (i + 1);
                    values.swap(i, j);
                }
                let repeats = args
                    .get(1)
                    .map(|a| {
                        if matches!(a.value.kind, ExprKind::Inf) {
                            usize::MAX
                        } else {
                            self.eval_const_num_in_graph(&a.value)
                                .unwrap_or(1.0)
                                .clamp(1.0, 10_000.0) as usize
                        }
                    })
                    .unwrap_or(1);
                DemandSpec::Seq { values, repeats }
            }
            "Dseries" => {
                let start = args
                    .first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(0.0);
                let step = args
                    .get(1)
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(1.0);
                let length = args
                    .get(2)
                    .map(|a| {
                        if matches!(a.value.kind, ExprKind::Inf) {
                            usize::MAX
                        } else {
                            self.eval_const_num_in_graph(&a.value)
                                .unwrap_or(8.0)
                                .clamp(1.0, 10_000.0) as usize
                        }
                    })
                    .unwrap_or(usize::MAX);
                DemandSpec::Series {
                    start,
                    step,
                    length,
                }
            }
            "Dgeom" => {
                let start = args
                    .first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(1.0);
                let grow = args
                    .get(1)
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(2.0);
                let length = args
                    .get(2)
                    .map(|a| {
                        if matches!(a.value.kind, ExprKind::Inf) {
                            usize::MAX
                        } else {
                            self.eval_const_num_in_graph(&a.value)
                                .unwrap_or(8.0)
                                .clamp(1.0, 10_000.0) as usize
                        }
                    })
                    .unwrap_or(usize::MAX);
                DemandSpec::Geom {
                    start,
                    grow,
                    length,
                }
            }
            _ => DemandSpec::Seq {
                values: self.extract_const_array(expr),
                repeats: usize::MAX,
            },
        }
    }

    /// Extract a sequence of numbers from a Demand UGen array argument,
    /// recursively unrolling nested Demand UGens such as `Dgeom`, `Dseries`,
    /// `Dseq`, `Dser`, and `Dstutter` inside `Dseq([...], inf)`.
    pub(super) fn extract_demand_array(&mut self, expr: &Expr) -> Vec<f64> {
        let mut out = Vec::new();
        if let ExprKind::Array(items) = &expr.kind {
            for item in items {
                if out.len() >= 256 {
                    break;
                }
                if let Some(n) = self.eval_const_num_in_graph(item) {
                    out.push(n);
                } else {
                    let sub = self.extract_demand_spec(item);
                    unroll_demand_spec(&sub, &mut out, 64);
                }
            }
        } else if let Some(n) = self.eval_const_num_in_graph(expr) {
            out.push(n);
        } else {
            let sub = self.extract_demand_spec(expr);
            unroll_demand_spec(&sub, &mut out, 64);
        }
        if out.is_empty() {
            out.push(0.0);
        }
        out
    }
}

pub(super) fn unroll_demand_spec(spec: &DemandSpec, out: &mut Vec<f64>, limit: usize) {
    if out.len() >= 256 || limit == 0 {
        return;
    }
    match spec {
        DemandSpec::Seq { values, repeats } => {
            let reps = (*repeats).min(limit);
            for _ in 0..reps {
                for &v in values {
                    if out.len() >= 256 {
                        return;
                    }
                    out.push(v);
                }
            }
        }
        DemandSpec::Ser { values, length } => {
            if values.is_empty() {
                return;
            }
            let len = (*length).min(limit);
            for i in 0..len {
                if out.len() >= 256 {
                    return;
                }
                out.push(values[i % values.len()]);
            }
        }
        DemandSpec::Series {
            start,
            step,
            length,
        } => {
            let len = (*length).min(limit);
            let mut v = *start;
            for _ in 0..len {
                if out.len() >= 256 {
                    return;
                }
                out.push(v);
                v += *step;
            }
        }
        DemandSpec::Geom {
            start,
            grow,
            length,
        } => {
            let len = (*length).min(limit);
            let mut v = *start;
            for _ in 0..len {
                if out.len() >= 256 {
                    return;
                }
                out.push(v);
                v *= *grow;
            }
        }
        DemandSpec::Stutter { n, inner } => {
            let mut sub = Vec::new();
            unroll_demand_spec(inner, &mut sub, limit);
            for v in sub {
                for _ in 0..(*n).min(32) {
                    if out.len() >= 256 {
                        return;
                    }
                    out.push(v);
                }
            }
        }
        DemandSpec::Affine { inner, mul, add } => {
            let mut sub = Vec::new();
            unroll_demand_spec(inner, &mut sub, limit);
            for v in sub {
                if out.len() >= 256 {
                    return;
                }
                out.push(v * mul + add);
            }
        }
        DemandSpec::MidiCps(inner) => {
            let mut sub = Vec::new();
            unroll_demand_spec(inner, &mut sub, limit);
            for v in sub {
                if out.len() >= 256 {
                    return;
                }
                out.push(440.0 * libm::pow(2.0, (v - 69.0) / 12.0));
            }
        }
        DemandSpec::MidiRatio(inner) => {
            let mut sub = Vec::new();
            unroll_demand_spec(inner, &mut sub, limit);
            for v in sub {
                if out.len() >= 256 {
                    return;
                }
                out.push(libm::pow(2.0, v / 12.0));
            }
        }
        DemandSpec::DbAmp(inner) => {
            let mut sub = Vec::new();
            unroll_demand_spec(inner, &mut sub, limit);
            for v in sub {
                if out.len() >= 256 {
                    return;
                }
                out.push(libm::pow(10.0, v / 20.0));
            }
        }
        DemandSpec::Rand { values, .. }
        | DemandSpec::Wrand { values, .. }
        | DemandSpec::Xrand { values, .. } => {
            for &v in values.iter().take(limit) {
                if out.len() >= 256 {
                    return;
                }
                out.push(v);
            }
        }
        DemandSpec::White { lo, hi, length } => {
            let len = (*length).min(limit).min(8);
            for i in 0..len {
                if out.len() >= 256 {
                    return;
                }
                let t = (i as f64 + 0.5) / len.max(1) as f64;
                out.push(lo + (hi - lo) * t);
            }
        }
        DemandSpec::IWhite { lo, hi, length } => {
            let len = (*length).min(limit).min(8);
            for i in 0..len {
                if out.len() >= 256 {
                    return;
                }
                let span = (*hi - *lo).max(0) + 1;
                out.push((*lo + (i as i64 % span)) as f64);
            }
        }
        DemandSpec::Brown { lo, hi, length, .. } => {
            let len = (*length).min(limit).min(8);
            let mid = 0.5 * (lo + hi);
            for _ in 0..len {
                if out.len() >= 256 {
                    return;
                }
                out.push(mid);
            }
        }
        DemandSpec::IBrown { lo, hi, length, .. } => {
            let len = (*length).min(limit).min(8);
            let mid = ((lo + hi) / 2) as f64;
            for _ in 0..len {
                if out.len() >= 256 {
                    return;
                }
                out.push(mid);
            }
        }
        DemandSpec::Switch { choices, .. } => {
            if let Some(first) = choices.first() {
                unroll_demand_spec(first, out, limit);
            }
        }
    }
}
