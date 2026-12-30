//! The stepwise family - transforms that read and keep `_steps`.
//!
//! Documentation text from the Strudel project (AGPL-3.0-or-later),
//! https://strudel.cc, where an entry carries upstream's words; entries this
//! port wrote itself say so in their own words.

use super::{
    DeclaredIn, FunctionArgument, Registry, add_full, add_step, arg_function, arg_time,
    stepwise_amount, stepwise_input_refusal, timed,
};
use crate::combinators as c;
use crate::ops::PatOps;
use rustel_fraction::Fraction;

const STEP_EARLY: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "stepearly",
    synonyms: &[],
    summary: "Shift the pattern by a number of steps.",
    description: "A positive amount moves each event later. On a four-step pattern, stepearly(1) has the same effect as late(0.25).",
    params: &[crate::reference::ReferenceParam {
        name: "amount",
        r#type: "number | Pattern",
        description: "Number of steps to shift.",
    }],
    examples: &["s(\"bd hh sd hh\").stepearly(\"<0 1>\")"],
    tags: &["stepwise"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

const STEP_LATE: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "steplate",
    description: "A positive amount moves each event earlier. On a four-step pattern, steplate(1) has the same effect as early(0.25).",
    examples: &["s(\"bd hh sd hh\").steplate(\"<0 1>\")"],
    ..STEP_EARLY
}
.linked();

const WITH_STEP: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "withStep",
    synonyms: &[],
    summary: "Choose which source step plays at each step.",
    description: "The function receives the step index and the number of steps per cycle. Return a source index. Indices start at zero and continue across cycles. Notes inside a step keep their order.",
    params: &[crate::reference::ReferenceParam {
        name: "select",
        r#type: "function",
        description: "Map the current step to a source step.",
    }],
    examples: &["note(\"[c3 d3] e3 g3\").withStep(i => -1 - i)"],
    tags: &["stepwise", "temporal"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

const FAIR_SHARE: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "fairShare",
    synonyms: &[],
    summary: "Reorder steps in a changing sequence.",
    description: "Select steps in Thue-Morse order. With two steps A and B, the first eight steps are A B B A B A A B.",
    params: &[],
    examples: &["s(\"bd hh\").fairShare().fast(4)"],
    tags: &["stepwise"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

const TAKE: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "take",
    synonyms: &[],
    summary: "*Experimental*",
    description: "*Experimental*\n\nTakes the given number of steps from a pattern (dropping the rest).\nA positive number will take steps from the start of a pattern, and a negative number from the end.",
    params: &[crate::reference::ReferenceParam {
        name: "amount",
        r#type: "number | Pattern",
        description: "number of steps to take; negative takes from the end",
    }],
    examples: &[
        "\"bd cp ht mt\".take(\"2\").sound()\n// The same as \"bd cp\".sound()",
        "\"bd cp ht mt\".take(\"1 2 3\").sound()\n// The same as \"bd bd cp bd cp ht\".sound()",
        "\"bd cp ht mt\".take(\"-1 -2 -3\").sound()\n// The same as \"mt ht mt cp ht mt\".sound()",
    ],
    tags: &["stepwise", "experimental"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

const DROP: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "drop",
    synonyms: &[],
    summary: "*Experimental*",
    description: "*Experimental*\n\nDrops the given number of steps from a pattern.\nA positive number will drop steps from the start of a pattern, and a negative number from the end.",
    params: &[crate::reference::ReferenceParam {
        name: "amount",
        r#type: "number | Pattern",
        description: "number of steps to drop; negative drops from the end",
    }],
    examples: &[
        "\"tha dhi thom nam\".drop(\"1\").sound().bank(\"mridangam\")",
        "\"tha dhi thom nam\".drop(\"-1\").sound().bank(\"mridangam\")",
        "\"tha dhi thom nam\".drop(\"0 1 2 3\").sound().bank(\"mridangam\")",
        "\"tha dhi thom nam\".drop(\"0 -1 -2 -3\").sound().bank(\"mridangam\")",
    ],
    tags: &["stepwise", "experimental"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

const EXPAND: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "expand",
    synonyms: &[],
    summary: "*Experimental*",
    description: "*Experimental*\n\nExpands the step size of the pattern by the given factor.",
    params: &[crate::reference::ReferenceParam {
        name: "factor",
        r#type: "number | Pattern",
        description: "factor to multiply the step count by",
    }],
    examples: &["sound(\"tha dhi thom nam\").bank(\"mridangam\").expand(\"3 2 1 1 2 3\").pace(8)"],
    tags: &["stepwise", "experimental"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

const EXTEND: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "extend",
    synonyms: &[],
    summary: "*Experimental*",
    description: "*Experimental*\n\n`extend` is similar to `fast` in that it increases its density, but it also increases the step count\naccordingly. So `stepcat(\"a b\".extend(2), \"c d\")` would be the same as `\"a b a b c d\"`, whereas\n`stepcat(\"a b\".fast(2), \"c d\")` would be the same as `\"[a b] [a b] c d\"`.",
    params: &[crate::reference::ReferenceParam {
        name: "factor",
        r#type: "number | Pattern",
        description: "factor to repeat the cycle by, scaling the step count to match",
    }],
    examples: &["stepcat(\n  sound(\"bd bd - cp\").extend(2),\n  sound(\"bd - sd -\")\n).pace(8)"],
    tags: &["stepwise", "experimental"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

const REPLICATE: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "replicate",
    synonyms: &[],
    summary: "*Experimental*",
    description: "*Experimental*\n\n`replicate` is similar to `fast` in that it increases its density, but it also increases the step count\naccordingly. So `stepcat(\"a b\".replicate(2), \"c d\")` would be the same as `\"a b a b c d\"`, whereas\n`stepcat(\"a b\".fast(2), \"c d\")` would be the same as `\"[a b] [a b] c d\"`.\n\nFor a pattern that changes across cycles, `replicate(2)` repeats each source cycle twice before advancing. `extend(2)` advances through the source cycles twice as fast.",
    params: &[crate::reference::ReferenceParam {
        name: "factor",
        r#type: "number | Pattern",
        description: "factor to repeat whole cycles by, scaling the step count to match",
    }],
    examples: &[
        "stepcat(\n  sound(\"bd bd - cp\").replicate(2),\n  sound(\"bd - sd -\")\n).pace(8)",
    ],
    tags: &["stepwise", "experimental"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

const CONTRACT: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "contract",
    synonyms: &[],
    summary: "*Experimental*",
    description: "*Experimental*\n\nContracts the step size of the pattern by the given factor. See also `expand`.",
    params: &[crate::reference::ReferenceParam {
        name: "factor",
        r#type: "number | Pattern",
        description: "factor to divide the step count by",
    }],
    examples: &[
        "sound(\"tha dhi thom nam\").bank(\"mridangam\").contract(\"3 2 1 1 2 3\").pace(8)",
    ],
    tags: &["stepwise", "experimental"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

const SHRINK: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "shrink",
    synonyms: &[],
    summary: "*Experimental*",
    description: "*Experimental*\n\nProgressively shrinks the pattern by 'n' steps until there's nothing left, or if a second value is given (using mininotation list syntax with `:`),\nthat number of times.\nA positive number will progressively drop steps from the start of a pattern, and a negative number from the end.",
    params: &[crate::reference::ReferenceParam {
        name: "amount",
        r#type: "number | Pattern",
        description: "steps to drop from one side each cycle; negative drops from the other side",
    }],
    examples: &[
        "\"tha dhi thom nam\".shrink(\"1\").sound()\n.bank(\"mridangam\")",
        "\"tha dhi thom nam\".shrink(\"-1\").sound()\n.bank(\"mridangam\")",
        "\"tha dhi thom nam\".shrink(\"1 -1\").sound().bank(\"mridangam\").pace(4)",
        "note(\"0 1 2 3 4 5 6 7\".scale(\"C:ritusen\")).sound(\"folkharp\")\n.shrink(\"1 -1\").pace(8)",
    ],
    tags: &["stepwise", "experimental"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

const GROW: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "grow",
    synonyms: &[],
    summary: "*Experimental*",
    description: "*Experimental*\n\nProgressively grows the pattern by 'n' steps until the full pattern is played, or if a second value is given (using mininotation list syntax with `:`),\nthat number of times.\nA positive number will progressively grow steps from the start of a pattern, and a negative number from the end.",
    params: &[crate::reference::ReferenceParam {
        name: "amount",
        r#type: "number | Pattern",
        description: "steps to add from one side each cycle; negative grows from the other side",
    }],
    examples: &[
        "\"tha dhi thom nam\".grow(\"1\").sound()\n.bank(\"mridangam\")",
        "\"tha dhi thom nam\".grow(\"-1\").sound()\n.bank(\"mridangam\")",
        "\"tha dhi thom nam\".grow(\"1 -1\").sound().bank(\"mridangam\").pace(4)",
        "note(\"0 1 2 3 4 5 6 7\".scale(\"C:ritusen\")).sound(\"folkharp\")\n.grow(\"1 -1\").pace(8)",
    ],
    tags: &["stepwise", "experimental"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

pub(super) fn register(r: &mut Registry) {
    // -- stepwise (_steps) ---------------------------------------------------
    // The score API for stepearly applies a positive delay.
    add_step(
        r,
        &["stepearly"],
        STEP_EARLY,
        2,
        false,
        crate::native_combinator!(|args, pat| timed("stepearly", || Ok(c::step_shift(
            pat,
            arg_time(args, 0)?,
            PatOps::late
        )))),
    );
    add_step(
        r,
        &["steplate"],
        STEP_LATE,
        2,
        false,
        crate::native_combinator!(|args, pat| timed("steplate", || Ok(c::step_shift(
            pat,
            arg_time(args, 0)?,
            PatOps::early
        )))),
    );
    add_full(
        r,
        DeclaredIn::PatternModule,
        &["withStep"],
        WITH_STEP,
        2,
        false,
        FunctionArgument::Step,
        crate::native_combinator!(|args, pat| c::with_step(pat, arg_function(args, 0))),
    );
    add_step(
        r,
        &["fairShare"],
        FAIR_SHARE,
        1,
        false,
        crate::native_combinator!(|_args, pat| c::fair_share(pat)),
    );

    add_step(
        r,
        &["take"],
        TAKE,
        2,
        false,
        crate::native_combinator!(|args, pat| timed("take", || Ok(c::take(
            &pat,
            arg_time(args, 0)?
        )))),
    );

    add_step(
        r,
        &["drop"],
        DROP,
        2,
        false,
        crate::native_combinator!(|args, pat| timed("drop", || Ok(c::drop(
            &pat,
            arg_time(args, 0)?
        )))),
    );

    add_step(
        r,
        &["expand"],
        EXPAND,
        2,
        false,
        crate::native_combinator!(|args, pat| timed("expand", || Ok(c::expand(
            &pat,
            arg_time(args, 0)?
        )))),
    );

    add_step(
        r,
        &["extend"],
        EXTEND,
        2,
        false,
        crate::native_combinator!(|args, pat| timed("extend", || Ok(c::extend(
            &pat,
            arg_time(args, 0)?
        )))),
    );

    add_step(
        r,
        &["replicate"],
        REPLICATE,
        2,
        false,
        crate::native_combinator!(|args, pat| timed("replicate", || Ok(c::replicate(
            &pat,
            arg_time(args, 0)?
        )))),
    );

    add_step(
        r,
        &["contract"],
        CONTRACT,
        2,
        false,
        crate::native_combinator!(|args, pat| timed("contract", || Ok(c::contract(
            &pat,
            arg_time(args, 0)?
        )))),
    );

    add_step(
        r,
        &["shrink"],
        SHRINK,
        2,
        false,
        crate::native_combinator!(|args, pat| {
            if pat.pat_steps().is_none() {
                c::shrink(&pat, Fraction::ZERO)
            } else {
                match stepwise_amount(args, 0) {
                    Ok(amount) => c::shrink(&pat, amount),
                    Err(_) => stepwise_input_refusal("shrink input"),
                }
            }
        }),
    );

    add_step(
        r,
        &["grow"],
        GROW,
        2,
        false,
        crate::native_combinator!(|args, pat| {
            if pat.pat_steps().is_none() {
                c::grow(&pat, Fraction::ZERO)
            } else {
                match stepwise_amount(args, 0) {
                    Ok(amount) => c::grow(&pat, amount),
                    Err(_) => stepwise_input_refusal("grow input"),
                }
            }
        }),
    );
}
