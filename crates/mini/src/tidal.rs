//! Pitches and chord voicings in Tidal mini-notation.

use rustel_core::{Pattern, Value, util};
use rustel_fraction::Fraction;

use super::{Ast, ParseError, Span, Tree};

/// How the surrounding Tidal call reads a word. For example, `f` can be a
/// sound, a pitch or a false step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Words {
    #[default]
    General,
    Notes,
    Flags,
}

impl Words {
    /// Compile Tidal literals with the same timing and locations as mini.
    pub fn pattern(self, src: &str, offset: Option<usize>) -> Result<Pattern, ParseError> {
        let tree = Tree::Tidal {
            words: self,
            remaining: super::MAX_MINI_RANGE,
        };
        let (ast, _) = super::read(src, tree)?;
        super::build_at(src, &ast, offset, self)
    }

    pub(super) fn atom(
        self,
        word: &str,
        private_span: Span,
        span: Span,
        remaining: &mut usize,
    ) -> Result<Ast, String> {
        if let Some(tones) = chord(word)? {
            *remaining = remaining
                .checked_sub(tones.len())
                .ok_or("too many Tidal chord tones in one pattern")?;
            if tones.is_empty() {
                return Ok(Ast::Silence { span });
            }
            // Every simultaneous voice highlights the same written chord.
            let items = tones
                .into_iter()
                .map(|tone| Ast::Atom {
                    value: tone.to_string(),
                    private_span: private_span.clone(),
                    span: span.clone(),
                })
                .collect();
            return Ok(Ast::Stack { items, span });
        }
        let value = self
            .number(word)
            .map_or_else(|| word.to_owned(), |n| n.to_string());
        Ok(Ast::Atom {
            value,
            private_span,
            span,
        })
    }

    /// Interpret a named value when a binding supplies a pattern.
    pub fn number(self, word: &str) -> Option<f64> {
        match (self, word) {
            (Self::Notes, _) => util::tidal_note(word),
            (Self::Flags, "t" | "true") => Some(1.0),
            (Self::Flags, "f" | "false") => Some(0.0),
            _ => None,
        }
    }
}

/// Boolean patterns keep both sides of the rhythm. A false pulse plays
/// the second pattern in `stitch`, so omitting it loses notes.
pub(super) fn euclid_flags(pattern: Pattern, pulses: i32, steps: usize, rotation: i32) -> Pattern {
    let bits = match rustel_core::euclid::bjorklund(pulses, steps) {
        Ok(bits) => bits,
        Err(error) => return rustel_core::query_error_pattern(error),
    };
    let flags = rustel_core::fastcat(
        bits.into_iter()
            .map(|bit| rustel_core::pure(Value::Bool(bit != 0)))
            .collect(),
    );
    flags
        .app_both_with(pattern, |bit, flag| {
            Value::Bool(bit.js_truthy() == flag.js_truthy())
        })
        .early(Fraction::new(i128::from(rotation), steps as i128))
}

/// Each chord has a single editor location regardless of its voice count.
pub fn leaf_locations(src: &str, offset: usize) -> Result<Vec<(usize, usize)>, ParseError> {
    super::locations(src, offset, Tree::TidalLocations)
}

/// Tidal chord names grouped by voicing. Arpeggios use this interval order.
pub const CHORDS: &[(&str, &[i8])] = &[
    ("major maj M", &[0, 4, 7]),
    ("aug plus sharp5", &[0, 4, 8]),
    ("six 6", &[0, 4, 7, 9]),
    ("sixNine six9 sixby9 6by9", &[0, 4, 7, 9, 14]),
    ("major7 maj7 M7", &[0, 4, 7, 11]),
    ("major9 maj9 M9", &[0, 4, 7, 11, 14]),
    ("add9", &[0, 4, 7, 14]),
    ("major11 maj11 M11", &[0, 4, 7, 11, 14, 17]),
    ("add11", &[0, 4, 7, 17]),
    ("major13 maj13 M13", &[0, 4, 7, 11, 14, 21]),
    ("add13", &[0, 4, 7, 21]),
    ("dom7", &[0, 4, 7, 10]),
    ("dom9", &[0, 4, 7, 14]),
    ("dom11", &[0, 4, 7, 17]),
    ("dom13", &[0, 4, 7, 21]),
    ("sevenFlat5 7f5", &[0, 4, 6, 10]),
    ("sevenSharp5 7s5", &[0, 4, 8, 10]),
    ("sevenFlat9 7f9", &[0, 4, 7, 10, 13]),
    ("nine", &[0, 4, 7, 10, 14]),
    ("eleven 11", &[0, 4, 7, 10, 14, 17]),
    ("thirteen 13", &[0, 4, 7, 10, 14, 17, 21]),
    ("minor min m", &[0, 3, 7]),
    ("diminished dim", &[0, 3, 6]),
    ("minorSharp5 msharp5 mS5", &[0, 3, 8]),
    ("minor6 min6 m6", &[0, 3, 7, 9]),
    (
        "minorSixNine minor69 min69 minSixNine m69 mSixNine m6by9",
        &[0, 3, 9, 7, 14],
    ),
    (
        "minor7flat5 minor7f5 min7flat5 min7f5 m7flat5 m7f5",
        &[0, 3, 6, 10],
    ),
    ("minor7 min7 m7", &[0, 3, 7, 10]),
    (
        "minor7sharp5 minor7s5 min7sharp5 min7s5 m7sharp5 m7s5",
        &[0, 3, 8, 10],
    ),
    (
        "minor7flat9 minor7f9 min7flat9 min7f9 m7flat9 m7f9",
        &[0, 3, 7, 10, 13],
    ),
    (
        "minor7sharp9 minor7s9 min7sharp9 min7s9 m7sharp9 m7s9",
        &[0, 3, 7, 10, 15],
    ),
    ("diminished7 dim7", &[0, 3, 6, 9]),
    ("minor9 min9 m9", &[0, 3, 7, 10, 14]),
    ("minor11 min11 m11", &[0, 3, 7, 10, 14, 17]),
    ("minor13 min13 m13", &[0, 3, 7, 10, 14, 17, 21]),
    ("minorMajor7 minMaj7 mmaj7", &[0, 3, 7, 11]),
    ("one 1", &[0]),
    ("five 5", &[0, 7]),
    ("sus2", &[0, 2, 7]),
    ("sus4", &[0, 5, 7]),
    ("sevenSus2 7sus2", &[0, 2, 7, 10]),
    ("sevenSus4 7sus4", &[0, 5, 7, 10]),
    ("nineSus4 ninesus4 9sus4", &[0, 5, 7, 10, 14]),
    ("sevenFlat10 7f10", &[0, 4, 7, 10, 15]),
    ("nineSharp5 9sharp5 9s5", &[0, 1, 13]),
    (
        "minor9sharp5 minor9s5 min9sharp5 min9s5 m9sharp5 m9s5",
        &[0, 1, 14],
    ),
    ("sevenSharp5flat9 7s5f9", &[0, 4, 8, 10, 13]),
    ("minor7sharp5flat9 m7sharp5flat9", &[0, 3, 8, 10, 13]),
    ("elevenSharp 11s", &[0, 4, 7, 10, 14, 18]),
    ("minor11sharp m11sharp m11s", &[0, 3, 7, 10, 14, 18]),
];

pub(super) fn chord(atom: &str) -> Result<Option<Vec<f64>>, String> {
    let Some((root, spec)) = atom.split_once('\'') else {
        return Ok(None);
    };
    let root = if root.is_empty() {
        0.0
    } else {
        util::tidal_note(root)
            .or_else(|| super::js_atom_number(root))
            .filter(|n| n.is_finite())
            .ok_or_else(|| format!("invalid chord root '{root}'"))?
    };
    let mut parts = spec.split('\'');
    let name = parts.next().unwrap_or_default();
    let (_, intervals) = CHORDS
        .iter()
        .find(|(names, _)| names.split_ascii_whitespace().any(|alias| alias == name))
        .ok_or_else(|| format!("unknown Tidal chord '{name}'"))?;
    let mut tones = intervals.iter().map(|&n| root + f64::from(n)).collect();
    for modifier in parts {
        modify(&mut tones, modifier)?;
    }
    Ok(Some(tones))
}

/// Each tone adds a parallel voice to the pattern at compile time.
const MAX_CHORD_TONES: usize = 128;

fn modify(tones: &mut Vec<f64>, modifier: &str) -> Result<(), String> {
    let number = |s: &str| {
        s.parse::<usize>()
            .map_err(|_| format!("invalid Tidal chord modifier '{modifier}'"))
    };
    match modifier.split_at_checked(1) {
        Some(("i", rest)) => {
            let count = if rest.bytes().all(|c| c == b'i') {
                modifier.len()
            } else {
                number(rest)?
            };
            invert(tones, count);
        }
        Some(("o", rest)) if rest.bytes().all(|c| c == b'o') => {
            if let [first, second, third, ..] = tones.as_mut_slice() {
                for _ in 0..modifier.len() {
                    *first -= 12.0;
                    *third -= 12.0;
                    std::mem::swap(second, third);
                }
            }
        }
        Some(("d", rest)) => {
            let drop = number(rest)?;
            if drop == 0 {
                return Err("a drop voicing counts from 1".into());
            }
            if let Some(index) = tones.len().checked_sub(drop) {
                tones[..=index].rotate_right(1);
                tones[0] -= 12.0;
            }
        }
        _ => {
            let count = number(modifier)?;
            if count > MAX_CHORD_TONES {
                return Err(format!(
                    "a Tidal chord can have at most {MAX_CHORD_TONES} tones"
                ));
            }
            let voices = tones.len();
            tones.truncate(count);
            if voices > 0 && count > voices {
                tones.reserve(count - voices);
                for i in voices..count {
                    tones.push(tones[i - voices] + 12.0);
                }
            }
        }
    }
    Ok(())
}

// Each full turn raises every voice an octave, regardless of the chord size.
fn invert(tones: &mut [f64], count: usize) {
    if tones.is_empty() {
        return;
    }
    let turns = count / tones.len();
    let remaining = count % tones.len();
    for (i, tone) in tones.iter_mut().enumerate() {
        *tone += 12.0 * (turns + usize::from(i < remaining)) as f64;
    }
    tones.rotate_left(remaining);
}
