use super::*;

/// Compile-time value held in top-level `var` / `~env` bindings.
#[derive(Clone, Debug)]
pub(super) enum TopVal {
    Num(f64),
    Bool(bool),
    Sym(String),
    Str(String),
    Nil,
    Array(Vec<TopVal>),
    Event(HashMap<String, TopVal>),
    Bus(BusHandle),
    Buffer(usize),
    Group(GroupHandle),
    Synth {
        id: usize,
        name: String,
    },
    Scale(ScScale),
    Tuning(ScTuning),
    NetAddr(NetAddrHandle),
    MidiOut(MidiOutHandle),
    EventPattern(EventPatternSpec),
    ValueStream(Box<ValueStream>),
    RoutineEvents(Vec<MaterializedEvent>),
    Closure {
        params: Arc<[Param]>,
        body: Arc<[Stmt]>,
        env: Arc<HashMap<String, TopVal>>,
    },
    Composed(Box<TopVal>, Box<TopVal>),
    Expr(Expr),
}

impl TopVal {
    pub(super) fn as_num(&self) -> Option<f64> {
        match self {
            Self::Num(n) => Some(*n),
            Self::Bus(b) => Some(b.index as f64),
            Self::Buffer(id) => Some(*id as f64),
            _ => None,
        }
    }

    pub(super) fn as_str_or_sym(&self) -> Option<&str> {
        match self {
            Self::Sym(s) | Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub(super) fn as_bool(&self) -> bool {
        match self {
            Self::Bool(b) => *b,
            Self::Num(n) => *n != 0.0,
            _ => false,
        }
    }

    pub(super) fn format_post(&self) -> String {
        match self {
            Self::Num(n) => {
                if n.is_infinite() {
                    if n.is_sign_negative() {
                        "-inf".to_owned()
                    } else {
                        "inf".to_owned()
                    }
                } else if n.fract() == 0.0 && n.abs() < 1e12 {
                    format!("{}", *n as i64)
                } else {
                    let s = format!("{n:.4}");
                    s.trim_end_matches('0').trim_end_matches('.').to_owned()
                }
            }
            Self::Bool(b) => b.to_string(),
            Self::Sym(s) => s.clone(),
            Self::Str(s) => s.clone(),
            Self::Nil => "nil".to_owned(),
            Self::Array(items) => {
                let parts: Vec<String> = items.iter().take(24).map(Self::format_post).collect();
                if items.len() > 24 {
                    format!("[ {}, ... ]", parts.join(", "))
                } else {
                    format!("[ {} ]", parts.join(", "))
                }
            }
            Self::Event(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                let parts: Vec<String> = keys
                    .into_iter()
                    .take(12)
                    .map(|k| format!("'{k}': {}", map[k].format_post()))
                    .collect();
                format!("( {} )", parts.join(", "))
            }
            Self::Bus(b) => format!(
                "Bus({}, {}, {}, localhost)",
                if b.is_control { "control" } else { "audio" },
                b.index,
                b.channels
            ),
            Self::Buffer(id) => format!("Buffer({id})"),
            Self::Group(g) => format!("Group({})", g.id),
            Self::Synth { id, name } => format!("Synth('{name}' : {id})"),
            Self::Scale(sc) => format!("Scale.{}", sc.name),
            Self::Tuning(t) => format!("Tuning.{}", t.name),
            Self::NetAddr(a) => format!("a NetAddr({}, {})", a.host, a.port),
            Self::MidiOut(m) => format!("a MIDIOut({})", m.port),
            Self::EventPattern(_) => "a Pbind".to_owned(),
            Self::ValueStream(_) => "a Pattern".to_owned(),
            Self::RoutineEvents(_) => "a Routine".to_owned(),
            Self::Closure { .. } => "a Function".to_owned(),
            Self::Composed(_, _) => "a BinaryOpFunction".to_owned(),
            Self::Expr(_) => "a Function".to_owned(),
        }
    }

    pub(super) fn to_imported_memo(
        &self,
        memo: &mut HashMap<usize, Arc<HashMap<String, ImportedVal>>>,
    ) -> Option<ImportedVal> {
        match self {
            Self::Num(n) => Some(ImportedVal::Num(*n)),
            Self::Bool(b) => Some(ImportedVal::Bool(*b)),
            Self::Str(s) => Some(ImportedVal::Str(s.clone())),
            Self::Bus(b) => Some(ImportedVal::Bus(*b)),
            Self::Buffer(id) => Some(ImportedVal::Buffer(*id)),
            Self::Array(items) => {
                let out = items
                    .iter()
                    .filter_map(|item| item.to_imported_memo(memo))
                    .collect();
                Some(ImportedVal::Array(out))
            }
            Self::Closure { params, body, env } => {
                let ptr = Arc::as_ptr(env) as usize;
                let imported_env = if let Some(cached) = memo.get(&ptr) {
                    Arc::clone(cached)
                } else {
                    let mut map = HashMap::with_capacity(env.len());
                    for (k, v) in env.as_ref() {
                        if let Some(iv) = v.to_imported_memo(memo) {
                            map.insert(k.clone(), iv);
                        }
                    }
                    let arc = Arc::new(map);
                    memo.insert(ptr, Arc::clone(&arc));
                    arc
                };
                Some(ImportedVal::Closure {
                    params: Arc::clone(params),
                    body: Arc::clone(body),
                    env: imported_env,
                })
            }
            Self::Composed(a, b) => Some(ImportedVal::Composed(
                Box::new(a.to_imported_memo(memo)?),
                Box::new(b.to_imported_memo(memo)?),
            )),
            _ => None,
        }
    }
}

pub(super) fn top_val_weight(val: &TopVal) -> usize {
    match val {
        TopVal::Array(items) => items
            .iter()
            .fold(1usize, |acc, item| acc.saturating_add(top_val_weight(item))),
        TopVal::Composed(a, b) => 1usize
            .saturating_add(top_val_weight(a))
            .saturating_add(top_val_weight(b)),
        _ => 1,
    }
}

pub(super) fn top_val_eq(a: &TopVal, b: &TopVal) -> bool {
    match (a, b) {
        (TopVal::Num(x), TopVal::Num(y)) => (x - y).abs() < 1e-9,
        (TopVal::Bool(x), TopVal::Bool(y)) => x == y,
        (TopVal::Sym(x) | TopVal::Str(x), TopVal::Sym(y) | TopVal::Str(y)) => x == y,
        (TopVal::Nil, TopVal::Nil) => true,
        _ => false,
    }
}

pub(super) fn const_pat_fn(val: f64) -> PatFn {
    Arc::new(move |_, _| PatVal::Num(val))
}

pub(super) fn top_val_to_pat_val(val: TopVal) -> PatVal {
    match val {
        TopVal::Num(n) => PatVal::Num(n),
        TopVal::Bool(b) => PatVal::Num(if b { 1.0 } else { 0.0 }),
        TopVal::Sym(s) | TopVal::Str(s) => {
            if s == "rest" {
                PatVal::Rest(0.25)
            } else {
                PatVal::Sym(s)
            }
        }
        TopVal::Scale(sc) => PatVal::Scale(Box::new(sc)),
        TopVal::Tuning(t) => PatVal::Tuning(Box::new(t)),
        TopVal::Bus(b) => PatVal::Num(b.index as f64),
        TopVal::Buffer(id) => PatVal::Num(id as f64),
        TopVal::Synth { id, .. } => PatVal::Num(id as f64),
        TopVal::Group(g) => PatVal::Num(g.id as f64),
        TopVal::Array(items) => PatVal::Array(items.into_iter().map(top_val_to_pat_val).collect()),
        TopVal::Nil => PatVal::Rest(0.25),
        _ => PatVal::Num(0.0),
    }
}

pub(super) fn eval_top_binary(
    op: BinOp,
    left: TopVal,
    right: TopVal,
    orig: &Expr,
) -> Result<TopVal, Diagnostic> {
    match (op, left, right) {
        (BinOp::Compose, a, b) => Ok(TopVal::Composed(Box::new(a), Box::new(b))),
        (BinOp::Coalesce, TopVal::Nil, b) => Ok(b),
        (BinOp::Coalesce, TopVal::Expr(_), b) => Ok(b),
        (BinOp::Coalesce, a, _) => Ok(a),
        (BinOp::At, TopVal::Array(arr), TopVal::Num(n)) => {
            if arr.is_empty() {
                Ok(TopVal::Nil)
            } else {
                let idx = (n.round() as isize).rem_euclid(arr.len() as isize) as usize;
                Ok(arr[idx].clone())
            }
        }
        (BinOp::At, a, b) => Ok(TopVal::Array(vec![a, b])),
        (BinOp::Concat, TopVal::Array(mut a), TopVal::Array(b)) => {
            let weight = a
                .iter()
                .chain(b.iter())
                .fold(1usize, |acc, v| acc.saturating_add(top_val_weight(v)));
            if weight > MAX_EVAL_VALUES {
                return Err(Diagnostic {
                    message: "supercollider: expression value limit exceeded".to_owned(),
                    offset: Some(orig.span.start),
                });
            }
            a.extend(b);
            Ok(TopVal::Array(a))
        }
        (BinOp::Concat, TopVal::Str(a), b) => Ok(TopVal::Str(format!("{a}{}", b.format_post()))),
        (BinOp::Concat, a, TopVal::Str(b)) => Ok(TopVal::Str(format!("{}{b}", a.format_post()))),
        (BinOp::Concat, TopVal::Array(mut a), b) => {
            a.push(b);
            Ok(TopVal::Array(a))
        }
        (BinOp::Range, TopVal::Num(a), TopVal::Num(b)) if a.is_finite() && b.is_finite() => {
            let start = a.round() as i64;
            let end = b.round() as i64;
            let len = end.abs_diff(start).min(256) as usize + 1;
            let step = if end >= start { 1i64 } else { -1i64 };
            let mut out = Vec::with_capacity(len);
            for i in 0..len {
                out.push(TopVal::Num(start.saturating_add(step * i as i64) as f64));
            }
            Ok(TopVal::Array(out))
        }
        (BinOp::Add, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Num(a + b)),
        (BinOp::Sub, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Num(a - b)),
        (BinOp::Mul, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Num(a * b)),
        (BinOp::Div, TopVal::Num(a), TopVal::Num(b)) if b != 0.0 => Ok(TopVal::Num(a / b)),
        (BinOp::Mod, TopVal::Num(a), TopVal::Num(b)) if b != 0.0 => {
            Ok(TopVal::Num(a.rem_euclid(b)))
        }
        (BinOp::Pow, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Num(libm::pow(a, b))),
        (BinOp::Lt, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Bool(a < b)),
        (BinOp::Le, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Bool(a <= b)),
        (BinOp::Gt, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Bool(a > b)),
        (BinOp::Ge, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Bool(a >= b)),
        (BinOp::Eq, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Bool((a - b).abs() < 1e-12)),
        (BinOp::Neq, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Bool((a - b).abs() >= 1e-12)),
        (BinOp::Eq, TopVal::Str(a), TopVal::Str(b)) => Ok(TopVal::Bool(a == b)),
        (BinOp::Neq, TopVal::Str(a), TopVal::Str(b)) => Ok(TopVal::Bool(a != b)),
        (BinOp::Eq, TopVal::Sym(a), TopVal::Sym(b)) => Ok(TopVal::Bool(a == b)),
        (BinOp::Neq, TopVal::Sym(a), TopVal::Sym(b)) => Ok(TopVal::Bool(a != b)),
        (BinOp::And, a, b) => Ok(TopVal::Bool(a.as_bool() && b.as_bool())),
        (BinOp::Or, a, b) => Ok(TopVal::Bool(a.as_bool() || b.as_bool())),
        (BinOp::BitAnd, TopVal::Num(a), TopVal::Num(b)) => {
            Ok(TopVal::Num(((a as i64) & (b as i64)) as f64))
        }
        (BinOp::Shl, TopVal::Num(a), TopVal::Num(b)) => {
            Ok(TopVal::Num(((a as i64) << ((b as u32).min(31))) as f64))
        }
        (BinOp::Shr, TopVal::Num(a), TopVal::Num(b)) => {
            Ok(TopVal::Num(((a as i64) >> ((b as u32).min(31))) as f64))
        }
        // Element-wise array + scalar arithmetic (very common in sclang!).
        (BinOp::Add, TopVal::Array(arr), TopVal::Num(b)) => Ok(TopVal::Array(
            arr.into_iter()
                .map(|v| match v {
                    TopVal::Num(a) => TopVal::Num(a + b),
                    other => other,
                })
                .collect(),
        )),
        (BinOp::Mul, TopVal::Array(arr), TopVal::Num(b)) => Ok(TopVal::Array(
            arr.into_iter()
                .map(|v| match v {
                    TopVal::Num(a) => TopVal::Num(a * b),
                    other => other,
                })
                .collect(),
        )),
        _ => Ok(TopVal::Expr(orig.clone())),
    }
}
