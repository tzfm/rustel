//! A `withStep` parameter is a number, not a pattern transformer.

use super::{BinaryOp, Held, MAX_DEPTH, MAX_STEPS, Native, Pattern, ScoreExpr, Turn, arithmetic};

enum StepIndex {
    Index,
    Number(f64),
    Negate(Box<Self>),
    Binary(BinaryOp, Box<(Self, Self)>),
}

impl StepIndex {
    fn read(held: &Held<'_>, param: &str, expr: &ScoreExpr, count: &mut usize) -> Option<Self> {
        // Bound both recursion here and the work repeated for every queried step.
        *count += 1;
        if *count > 32 {
            return None;
        }
        Some(match expr {
            ScoreExpr::Name(name) if held.text(*name) == param => Self::Index,
            ScoreExpr::Number(value) => Self::Number(*value),
            ScoreExpr::Negate(inner) => {
                Self::Negate(Box::new(Self::read(held, param, held.at(*inner), count)?))
            }
            ScoreExpr::Binary { op, left, right } => Self::Binary(
                *op,
                Box::new((
                    Self::read(held, param, held.at(*left), count)?,
                    Self::read(held, param, held.at(*right), count)?,
                )),
            ),
            _ => return None,
        })
    }

    fn select(&self, index: f64) -> f64 {
        match self {
            Self::Index => index,
            Self::Number(value) => *value,
            Self::Negate(inner) => -inner.select(index),
            Self::Binary(op, pair) => arithmetic(*op, pair.0.select(index), pair.1.select(index)),
        }
    }
}

impl<'p> Turn<'p> {
    pub(super) fn with_step(&mut self, pat: Pattern, args: &[ScoreExpr]) -> Option<Native<'p>> {
        let [ScoreExpr::Arrow(id)] = args else {
            return None;
        };
        let function = self.held.function(*id);
        let [parameter] = function.parameters.as_slice() else {
            return None;
        };
        if !function.bindings.is_empty() {
            return None;
        }
        let mut count = 1;
        let param = self.held.text(*parameter);
        let select = StepIndex::read(self.held, param, &function.result, &mut count)?;
        self.steps += count;
        if self.steps > MAX_STEPS || self.depth + count > MAX_DEPTH {
            return None;
        }
        let reordered =
            rustel_core::combinators::with_step_by(pat.as_pure_pattern()?, move |i, _| {
                Some(select.select(i))
            });
        Some(Native::Pattern(reordered.pattern().clone()))
    }
}
