/*
print.rs - One log line for each event, written when the event sounds
Line format adapted from Strudel packages/draw/print.mjs.
Copyright (C) 2022 Strudel contributors

Rust implementation and additions:
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

//! `pattern.print()`: each event carries a `[print(line:N)] time: values`
//! log line, which the host writes when the event sounds.

use crate::{Hap, Pattern, SpanUse, util::js_round, value::Value};

/// How [`Pattern::print`] writes the line of an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrintFormat {
    /// The N of the `print(line:N)` label: the position of the call among
    /// the `print()` calls of one score.
    call: u32,
    /// Decimal digits of the event time. 0 shows only the cycle.
    round: u32,
    /// Integer digits reserved for the cycle, so the values stay aligned.
    padding: u32,
}

impl PrintFormat {
    /// Decimal digits of the event time when the score gives none.
    pub const DEFAULT_ROUND: u32 = 4;
    /// Integer digits reserved for the cycle when the score gives none.
    pub const DEFAULT_PADDING: u32 = 3;
    /// 10^22 is the largest power of ten an `f64` holds exactly, so up to
    /// this limit the rounding factor is the exact power of ten.
    const MAX_ROUND: u32 = 22;
    /// A cycle number has at most 20 digits. The limit keeps each line short
    /// when a score asks for a wider column.
    const MAX_PADDING: u32 = 64;

    /// The format of the `call`th `print()` of a score, counting from 1.
    /// `round` and `padding` above their limits use the limit.
    pub fn new(call: u32, round: u32, padding: u32) -> Self {
        Self {
            call,
            round: round.min(Self::MAX_ROUND),
            padding: padding.min(Self::MAX_PADDING),
        }
    }

    /// The line of `hap`: its label, the begin of its whole (or of its part
    /// for a continuous hap), and its values in compact form.
    pub fn line(&self, hap: &Hap) -> String {
        let entry = self.entry(hap.whole_or_part().begin.to_f64(), &hap.value.show());
        format!("[print(line:{})] {entry}", self.call)
    }

    /// The text of [`Self::line`] after its label: `begin`, in cycles, and
    /// the values `shown`.
    pub fn entry(&self, begin: f64, shown: &str) -> String {
        let padding = self.padding as usize;
        let (time, width) = if self.round == 0 {
            (begin.floor(), padding)
        } else {
            let factor = 10_f64.powi(self.round as i32);
            let time = js_round(begin * factor) / factor;
            (time, padding + self.round as usize + 1)
        };
        format!("{:<width$}: {shown}", Value::F64(time).show())
    }
}

impl Pattern {
    /// This pattern, each event of which carries the `format` line as its
    /// log line. The values do not change.
    ///
    /// The line shows the event as it is here. A transform applied after
    /// this call, such as `late` or `gain`, does not change the line.
    pub fn print(&self, format: PrintFormat) -> Self {
        let mut pattern = self
            .map_haps_preserving_live(
                move |hap| {
                    let hap = hap.clone();
                    if crate::combinators::is_group_update(&hap.value) {
                        return Some(hap);
                    }
                    let line = format.line(&hap);
                    Some(hap.with_log_line_context(line))
                },
                SpanUse::Reads,
            )
            .with_steps_of(self);
        pattern.set_pure_loc_raw(self.pure_loc_raw());
        pattern
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TimeSpan;
    use rustel_fraction::Fraction;

    fn hap(begin: Fraction, value: Value) -> Hap {
        let whole = TimeSpan::new(begin, begin + Fraction::new(1, 4));
        Hap::new(Some(whole), whole, value)
    }

    fn sound(name: &str) -> Value {
        Value::object([
            ("s".to_owned(), Value::Str(name.into())),
            ("gain".to_owned(), Value::F64(0.5)),
        ])
    }

    #[test]
    fn a_line_has_the_label_the_padded_time_and_the_compact_values() {
        let format = PrintFormat::new(1, PrintFormat::DEFAULT_ROUND, PrintFormat::DEFAULT_PADDING);
        assert_eq!(
            format.line(&hap(Fraction::new(1, 4), sound("bd"))),
            "[print(line:1)] 0.25    : s:bd gain:0.5"
        );
        assert_eq!(
            format.line(&hap(Fraction::new(37, 3), sound("sd"))),
            "[print(line:1)] 12.3333 : s:sd gain:0.5"
        );
    }

    #[test]
    fn round_sets_the_decimal_digits_and_zero_shows_only_the_cycle() {
        let begin = Fraction::new(7, 4);
        let line = |round| PrintFormat::new(2, round, 3).line(&hap(begin, Value::F64(60.0)));
        assert_eq!(line(1), "[print(line:2)] 1.8  : 60");
        assert_eq!(line(0), "[print(line:2)] 1  : 60");
    }

    #[test]
    fn a_cycle_wider_than_the_padding_shows_every_digit() {
        let format = PrintFormat::new(1, 0, 2);
        assert_eq!(
            format.line(&hap(Fraction::new(3, 1), Value::F64(1.0))),
            "[print(line:1)] 3 : 1"
        );
        assert_eq!(
            format.line(&hap(Fraction::new(123, 1), Value::F64(1.0))),
            "[print(line:1)] 123: 1"
        );
    }

    #[test]
    fn a_large_round_shows_every_digit_the_time_has() {
        let line = PrintFormat::new(1, 20, 3).line(&hap(Fraction::new(1, 3), Value::F64(1.0)));
        assert_eq!(line, "[print(line:1)] 0.3333333333333333      : 1");
    }

    #[test]
    fn round_and_padding_above_their_limits_use_the_limits() {
        assert_eq!(
            PrintFormat::new(1, u32::MAX, u32::MAX),
            PrintFormat::new(1, PrintFormat::MAX_ROUND, PrintFormat::MAX_PADDING)
        );
    }

    #[test]
    fn printing_keeps_the_values_and_adds_one_line_to_each_hap() {
        let pattern = crate::fastcat(vec![crate::pure(sound("bd")), crate::pure(sound("sd"))]);
        let printed = pattern.print(PrintFormat::new(1, 4, 3));
        let plain = pattern.query_arc(Fraction::ZERO, Fraction::ONE);
        let haps = printed.query_arc(Fraction::ZERO, Fraction::ONE);
        assert_eq!(
            haps.iter().map(|hap| &hap.value).collect::<Vec<_>>(),
            plain.iter().map(|hap| &hap.value).collect::<Vec<_>>()
        );
        assert_eq!(
            haps.iter().map(Hap::log_line).collect::<Vec<_>>(),
            [
                Some("[print(line:1)] 0       : s:bd gain:0.5"),
                Some("[print(line:1)] 0.5     : s:sd gain:0.5"),
            ]
        );
        assert_eq!(printed.steps(), pattern.steps());
    }
}
