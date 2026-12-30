//! Euclidean rhythms.
//!
//! Documentation text from the Strudel project (AGPL-3.0-or-later),
//! https://strudel.cc, where an entry carries upstream's words; entries this
//! port wrote itself say so in their own words.

use super::{JoinKind, Registry, add, add_joined, arg_count, arg_number, arg_time, timed};
use crate::Value;
use crate::combinators as c;

const EUCLID: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "euclid",
    synonyms: &[],
    summary: "Changes the structure of the pattern to form an Euclidean rhythm.",
    description: "Spreads pulses as evenly as possible across the steps. Negative pulses select the gaps. Negative steps hold each pulse until the next. When the pulse count exceeds the step count, the rhythm extends across enough cycles to fit the pulses.",
    params: &[
        crate::reference::ReferenceParam {
            name: "pulses",
            r#type: "number",
            description: "the number of onsets/beats",
        },
        crate::reference::ReferenceParam {
            name: "steps",
            r#type: "number",
            description: "the number of steps to fill",
        },
    ],
    examples: &["// The Cuban tresillo pattern.\nnote(\"c3\").euclid(3,8)"],
    tags: &["temporal"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

const EUCLID_ROT: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "euclidRot",
    synonyms: &["euclidrot"],
    summary: "a Euclidean rhythm with its starting point rotated",
    description: "euclid with a third argument: euclidRot(pulses, steps, rotation) spreads the pulses as evenly as possible and then rotates the circle of steps, so the same rhythm starts somewhere else. Steps beyond the engine's ceiling refuse the query rather than rendering.",
    params: &[
        crate::reference::ReferenceParam {
            name: "pulses",
            r#type: "number | Pattern",
            description: "how many steps sound",
        },
        crate::reference::ReferenceParam {
            name: "steps",
            r#type: "number | Pattern",
            description: "the length of the rhythm",
        },
        crate::reference::ReferenceParam {
            name: "rotation",
            r#type: "number | Pattern",
            description: "steps to rotate the rhythm by",
        },
    ],
    examples: &["s(\"bd*8\").euclidRot(3, 8, \"<0 1 2 3>\")"],
    tags: &["rhythm", "euclid"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

const BJORK: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "bjork",
    synonyms: &[],
    summary: "a Euclidean rhythm, spelled as one [pulses, steps, rotation] value",
    description: "Björklund's algorithm spread as evenly as possible: bjork([3, 8]) or bjork(\"3:8\") keeps 3 of 8 steps. A mini sequence such as \"[3 8]\" is two values, one after the other, not one rhythm. The third slot rotates the rhythm, and a missing steps falls back to pulses, a missing rotation to 0. Steps beyond the engine's ceiling refuse the query rather than rendering. The same rhythm as euclid(pulses, steps, rotation), spelled as a single value.",
    params: &[crate::reference::ReferenceParam {
        name: "value",
        r#type: "string | Pattern",
        description: "[pulses, steps?, rotation?] or \"pulses:steps:rotation\"; steps defaults to pulses, rotation to 0",
    }],
    examples: &["s(\"bd*8\").bjork([3, 8, 1])"],
    tags: &["rhythm", "euclid"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

const EUCLID_LEGATO: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "euclidLegato",
    synonyms: &[],
    summary: "Similar to `euclid`, but each pulse is held until the next pulse, so there will be no gaps.",
    description: "Holds each pulse until the next pulse. It takes no rotation: euclidLegatoRot rotates. Negative pulses select the gaps before extending them. Negative steps use ordinary pulses with gaps. Extra pulses extend the rhythm across more cycles.",
    params: &[
        crate::reference::ReferenceParam {
            name: "pulses",
            r#type: "number",
            description: "the number of onsets/beats",
        },
        crate::reference::ReferenceParam {
            name: "steps",
            r#type: "number",
            description: "the number of steps to fill",
        },
    ],
    examples: &["note(\"c3\").euclidLegato(3,8)"],
    tags: &["temporal"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

const EUCLID_LEGATO_ROT: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "euclidLegatoRot",
    synonyms: &[],
    summary: "Similar to `euclid`, but each pulse is held until the next pulse, so there will be no gaps, and has an additional parameter for 'rotating' the resulting sequence",
    description: "Similar to `euclid`, but each pulse is held until the next pulse,\nso there will be no gaps, and has an additional parameter for 'rotating'\nthe resulting sequence",
    params: &[
        crate::reference::ReferenceParam {
            name: "pulses",
            r#type: "number",
            description: "the number of onsets/beats",
        },
        crate::reference::ReferenceParam {
            name: "steps",
            r#type: "number",
            description: "the number of steps to fill",
        },
        crate::reference::ReferenceParam {
            name: "rotation",
            r#type: "number",
            description: "offset in steps",
        },
    ],
    examples: &["note(\"c3\").euclidLegatoRot(3,5,2)"],
    tags: &["temporal"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

const EUCLIDISH: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "euclidish",
    synonyms: &["eish"],
    summary: "A 'euclid' variant with an additional parameter that morphs the resulting rhythm from 0 (no morphing) to 1 (completely 'even').",
    description: "A 'euclid' variant with an additional parameter that morphs the resulting\nrhythm from 0 (no morphing) to 1 (completely 'even'). For example\n`sound(\"bd\").euclidish(3,8,0)` would be the same as\n`sound(\"bd\").euclid(3,8)`, and `sound(\"bd\").euclidish(3,8,1)` would be the\nsame as `sound(\"bd bd bd\")`. `sound(\"bd\").euclidish(3,8,0.5)` would have a\ngroove somewhere between.\nInspired by the work of Malcom Braff.",
    params: &[
        crate::reference::ReferenceParam {
            name: "pulses",
            r#type: "number",
            description: "the number of onsets",
        },
        crate::reference::ReferenceParam {
            name: "steps",
            r#type: "number",
            description: "the number of steps to fill",
        },
        crate::reference::ReferenceParam {
            name: "groove",
            r#type: "number",
            description: "exists between the extremes of 0 (straight euclidian) and 1 (straight pulse)",
        },
    ],
    examples: &["sound(\"hh\").euclidish(7,12,sine.slow(8))\n.pan(sine.slow(8))"],
    tags: &["temporal"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

pub(super) fn register(r: &mut Registry) {
    // -- euclidean rhythms ---------------------------------------------------
    add_joined(
        r,
        &["euclid"],
        EUCLID,
        3,
        false,
        JoinKind::Euclid,
        crate::native_combinator!(|args, pat| timed("euclid", || Ok(c::euclid_with_steps(
            &pat,
            arg_count(args, 0)? as i32,
            arg_number(args, 1),
            0
        )))),
    );

    add_joined(
        r,
        &["euclidRot", "euclidrot"],
        EUCLID_ROT,
        4,
        false,
        JoinKind::Euclid,
        crate::native_combinator!(|args, pat| timed("euclidRot", || Ok(c::euclid_with_steps(
            &pat,
            arg_count(args, 0)? as i32,
            arg_number(args, 1),
            arg_number(args, 2) as i32
        )))),
    );

    add(
        r,
        &["bjork"],
        BJORK,
        2,
        false,
        crate::native_combinator!(|args, pat| timed("bjork", || {
            let value = args.first().unwrap_or(&Value::Undefined);
            if let Value::List(numbers) = value {
                arg_count(numbers, 0)?;
            } else {
                arg_count(args, 0)?;
            }
            Ok(c::bjork(&pat, value))
        })),
    );

    add_joined(
        r,
        &["euclidLegato"],
        EUCLID_LEGATO,
        3,
        false,
        JoinKind::Euclid,
        crate::native_combinator!(
            |args, pat| timed("euclidLegato", || Ok(c::euclid_with_steps(
                &pat,
                arg_count(args, 0)? as i32,
                -arg_number(args, 1),
                0
            )))
        ),
    );

    add_joined(
        r,
        &["euclidLegatoRot"],
        EUCLID_LEGATO_ROT,
        4,
        false,
        JoinKind::Euclid,
        crate::native_combinator!(|args, pat| timed("euclidLegatoRot", || Ok(
            c::euclid_with_steps(
                &pat,
                arg_count(args, 0)? as i32,
                -arg_number(args, 1),
                arg_number(args, 2) as i32
            )
        ))),
    );

    add_joined(
        r,
        &["euclidish", "eish"],
        EUCLIDISH,
        4,
        false,
        JoinKind::Euclid,
        crate::native_combinator!(|args, pat| timed("euclidish", || Ok(c::euclidish(
            &pat,
            arg_count(args, 0)? as i32,
            arg_count(args, 1)? as i32,
            arg_time(args, 2)?
        )))),
    );
}
