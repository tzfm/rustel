//! Interpolate discrete values at the start of the query.

use crate::extension_node::ExtensionPatternNode;
use crate::purity::PurePattern;
use crate::{Hap, Pattern, State, TimeSpan, Value};
use rustel_fraction::Fraction;
use std::collections::BTreeMap;

struct Smooth(Pattern);

impl Pattern {
    pub(crate) fn smooth(self) -> Self {
        Self::extension_node(Smooth(self))
    }
}

impl PurePattern {
    pub(crate) fn smooth(self) -> Self {
        Self::assert_pure(self.0.smooth())
    }
}

impl ExtensionPatternNode for Smooth {
    fn kind(&self) -> &'static str {
        "core:smooth"
    }

    fn children(&self) -> &[Pattern] {
        std::slice::from_ref(&self.0)
    }

    fn drain_children(&mut self, out: &mut Vec<Pattern>) {
        crate::take_child(&mut self.0, out);
    }

    fn volatile(&self) -> bool {
        false
    }

    fn query(&self, state: &State) -> Vec<Hap> {
        let mut haps = self.0.query(state);
        let Some(end) = haps.iter().filter_map(|h| h.whole().map(|w| w.end)).max() else {
            if !haps.is_empty() {
                crate::signal_query_error(|| "smooth needs discrete events".into());
            }
            return Vec::new();
        };
        // A value after a rest must not pull the preceding note towards it.
        let mut after = self.0.query(&state.set_span(TimeSpan::new(end, end)));
        // A pair from a score callback still belongs to the script runtime.
        for hap in haps.iter_mut().chain(&mut after) {
            if hap.value.contains_js_value() {
                hap.value = crate::materialize_js_value(&hap.value);
            }
        }
        let time = state.span.begin;
        if let [hap] = haps.as_slice() {
            let next = after
                .iter()
                .rfind(|h| h.whole().is_some_and(|w| w.begin == end));
            return interpolate(time, hap, next).into_iter().collect();
        }
        // A chord contributes its last voice as the next value.
        let onsets: BTreeMap<_, _> = haps
            .iter()
            .chain(&after)
            .filter_map(|h| h.whole().map(|w| (w.begin, h)))
            .collect();
        haps.iter()
            .filter_map(|hap| {
                let next = hap.whole().and_then(|w| onsets.get(&w.end).copied());
                interpolate(time, hap, next)
            })
            .collect()
    }
}

fn number(value: &Value) -> Option<f64> {
    crate::util::parse_numeral(value)
        .map_err(|error| crate::signal_query_error(move || format!("smooth: {error}")))
        .ok()
}

fn interpolate(time: Fraction, hap: &Hap, next: Option<&Hap>) -> Option<Hap> {
    let Some(whole) = hap.whole() else {
        crate::signal_query_error(|| "smooth needs discrete events".into());
        return None;
    };
    let progress = time
        .max(whole.begin)
        .checked_sub(whole.begin)
        .and_then(|offset| offset.checked_div(whole.end.checked_sub(whole.begin)?));
    let Some(progress) = progress else {
        crate::refuse_native_fraction("smooth");
        return None;
    };
    let (start, end, next) = match &hap.value {
        Value::List(values) => (number(values.first()?)?, number(values.get(1)?)?, None),
        value => {
            let start = number(value)?;
            let end = match next.map(|h| &h.value) {
                Some(Value::List(values)) => number(values.first()?)?,
                Some(value) => number(value)?,
                None => start,
            };
            (start, end, next)
        }
    };
    let result = start + (end - start) * progress.to_f64();
    Some(match next {
        Some(next) => hap.combine_context(next).map_value(|_| Value::F64(result)),
        None => hap.with_value(|_| Value::F64(result)),
    })
}
