use super::*;

impl<'r> GraphBuilder<'r> {
    pub(super) fn unwrap_ref_expr(expr: &Expr) -> &Expr {
        match &expr.kind {
            ExprKind::Call { callee, args } if ident_name(callee) == Some("Ref") => {
                args.first().map(|a| &a.value).unwrap_or(expr)
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } if ident_name(receiver) == Some("Ref") && method == "new" => {
                args.first().map(|a| &a.value).unwrap_or(expr)
            }
            _ => expr,
        }
    }

    pub(super) fn spec_has_dynamic_nodes(&mut self, expr: &Expr) -> bool {
        let inner = Self::unwrap_ref_expr(expr);
        if let ExprKind::Array(parts) = &inner.kind {
            for part in parts.iter().take(3) {
                if let ExprKind::Array(items) = &part.kind {
                    for it in items {
                        if self.eval_const_num_in_graph(it).is_none() {
                            return true;
                        }
                    }
                } else if !matches!(part.kind, ExprKind::Nil)
                    && self.eval_const_num_in_graph(part).is_none()
                {
                    return true;
                }
            }
            false
        } else {
            true
        }
    }

    #[allow(clippy::type_complexity)]
    pub(super) fn extract_dynamic_bank_spec(
        &mut self,
        expr: &Expr,
        span: Span,
    ) -> Result<(Vec<usize>, Vec<usize>, Vec<usize>), Diagnostic> {
        let inner = Self::unwrap_ref_expr(expr);
        let eval_list = |this: &mut Self, e: &Expr| -> Result<Vec<usize>, Diagnostic> {
            if matches!(e.kind, ExprKind::Nil) {
                return Ok(Vec::new());
            }
            if let ExprKind::Array(items) = &e.kind {
                let mut out = Vec::with_capacity(items.len().min(32));
                for it in items.iter().take(32) {
                    let sig = this.eval_expr(it)?;
                    out.push(sig.first());
                }
                return Ok(out);
            }
            match this.eval_val(e)? {
                GraphVal::List(items) => {
                    let mut out = Vec::with_capacity(items.len().min(32));
                    for it in items.into_iter().take(32) {
                        if let Some(sig) = it.into_signal() {
                            out.push(sig.first());
                        }
                    }
                    Ok(out)
                }
                GraphVal::Sig(sig) => Ok(sig.channels().into_iter().take(32).collect()),
                _ => Ok(Vec::new()),
            }
        };
        if let ExprKind::Array(parts) = &inner.kind {
            let freqs = parts
                .first()
                .map(|e| eval_list(self, e))
                .transpose()?
                .unwrap_or_default();
            let amps = parts
                .get(1)
                .map(|e| eval_list(self, e))
                .transpose()?
                .unwrap_or_default();
            let thirds = parts
                .get(2)
                .map(|e| eval_list(self, e))
                .transpose()?
                .unwrap_or_default();
            return Ok((freqs, amps, thirds));
        }
        if let GraphVal::List(parts) = self.eval_val(inner)? {
            let gv_to_ids = |gv: Option<&GraphVal>| -> Vec<usize> {
                match gv {
                    Some(GraphVal::List(items)) => items
                        .iter()
                        .take(32)
                        .filter_map(|it| it.clone().into_signal().map(|s| s.first()))
                        .collect(),
                    Some(GraphVal::Sig(sig)) => sig.channels().into_iter().take(32).collect(),
                    _ => Vec::new(),
                }
            };
            return Ok((
                gv_to_ids(parts.first()),
                gv_to_ids(parts.get(1)),
                gv_to_ids(parts.get(2)),
            ));
        }
        let f_def = self.push_const(440.0, span)?;
        Ok((vec![f_def], Vec::new(), Vec::new()))
    }

    pub(super) fn extract_klank_modes(&mut self, expr: &Expr) -> Vec<KlankMode> {
        // Expects `[[freqs], [amps], [decays]]` (or `Ref([[freqs], ...])`).
        let inner = match &expr.kind {
            ExprKind::Call { callee, args } if ident_name(callee) == Some("Ref") => {
                args.first().map(|a| &a.value).unwrap_or(expr)
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } if ident_name(receiver) == Some("Ref") && method == "new" => {
                args.first().map(|a| &a.value).unwrap_or(expr)
            }
            _ => expr,
        };
        let (freqs, amps, decays) = if let ExprKind::Array(parts) = &inner.kind {
            (
                parts
                    .first()
                    .map(|e| self.extract_const_array(e))
                    .unwrap_or_else(|| vec![440.0, 880.0]),
                parts
                    .get(1)
                    .map(|e| self.extract_const_array(e))
                    .unwrap_or_default(),
                parts
                    .get(2)
                    .map(|e| self.extract_const_array(e))
                    .unwrap_or_default(),
            )
        } else if let Ok(GraphVal::List(parts)) = self.eval_val(inner) {
            let extract_gv = |gv: Option<&GraphVal>| -> Vec<f64> {
                match gv {
                    Some(GraphVal::List(items)) => items
                        .iter()
                        .filter_map(|it| {
                            it.clone()
                                .into_signal()
                                .and_then(|s| self.const_val(s.first()))
                        })
                        .collect(),
                    Some(GraphVal::Sig(sig)) => sig
                        .channels()
                        .into_iter()
                        .filter_map(|id| self.const_val(id))
                        .collect(),
                    _ => Vec::new(),
                }
            };
            (
                extract_gv(parts.first()),
                extract_gv(parts.get(1)),
                extract_gv(parts.get(2)),
            )
        } else {
            return vec![KlankMode {
                freq: 440.0,
                amp: 0.5,
                decay: 0.5,
            }];
        };
        let freqs = if freqs.is_empty() {
            vec![440.0, 880.0]
        } else {
            freqs
        };
        freqs
            .into_iter()
            .take(16)
            .enumerate()
            .map(|(i, freq)| KlankMode {
                freq: freq.max(20.0),
                amp: amps.get(i).copied().unwrap_or(1.0),
                decay: decays.get(i).copied().unwrap_or(1.0).max(0.005),
            })
            .collect()
    }

    pub(super) fn compile_named_control(
        &mut self,
        ctrl_name: &str,
        method: &str,
        args: &[Arg],
        span: Span,
    ) -> Result<GraphVal, Diagnostic> {
        let rate = match method {
            "ar" => Rate::Audio,
            "ir" => Rate::Scalar,
            _ => Rate::Control,
        };
        let lag_secs = args
            .get(1)
            .and_then(|a| self.eval_const_num_in_graph(&a.value))
            .filter(|t| t.is_finite() && *t > 0.0);
        // Array default `\freqs.kr([220, 330, 440])` -> multichannel named controls.
        if let Some(first_arg) = args.first()
            && matches!(first_arg.value.kind, ExprKind::Array(_))
        {
            let vals = self.extract_const_array(&first_arg.value);
            let mut chs = Vec::with_capacity(vals.len().max(1));
            for (i, v) in vals.into_iter().enumerate() {
                let name = if i == 0 {
                    ctrl_name.to_owned()
                } else {
                    format!("{ctrl_name}_{i}")
                };
                let mut id = self.push(rate, UgenOp::Param { name, default: v }, span)?;
                if let Some(lag) = lag_secs {
                    let t_id = self.push_const(lag, span)?;
                    id = self.push(
                        rate,
                        UgenOp::Lag {
                            input: id,
                            time: t_id,
                            order: 1,
                        },
                        span,
                    )?;
                }
                chs.push(id);
            }
            return Ok(GraphVal::Sig(match Signal::from_ids(chs) {
                Some(sig) => sig,
                None => Signal::Mono(self.push_const(0.0, span)?),
            }));
        }
        let default = args
            .first()
            .and_then(|a| self.eval_const_num_in_graph(&a.value))
            .unwrap_or(match ctrl_name {
                "freq" => 440.0,
                "gate" => 1.0,
                "amp" => 0.25,
                _ => 0.0,
            });
        let op = match ctrl_name {
            "freq" => UgenOp::Freq,
            "gate" => UgenOp::Gate,
            _ => UgenOp::Param {
                name: ctrl_name.to_owned(),
                default,
            },
        };
        let mut id = self.push(rate, op, span)?;
        if let Some(lag) = lag_secs {
            let t_id = self.push_const(lag, span)?;
            id = self.push(
                rate,
                UgenOp::Lag {
                    input: id,
                    time: t_id,
                    order: 1,
                },
                span,
            )?;
        }
        Ok(GraphVal::Sig(Signal::Mono(id)))
    }
}
