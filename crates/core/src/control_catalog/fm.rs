use super::{ControlRow, ReferenceEntry, ReferenceParam};

macro_rules! fm_op_row {
    (
        $ident:ident,
        names: $names:expr,
        aliases: $aliases:expr,
        name: $name:expr,
        synonyms: $synonyms:expr,
        summary: $summary:expr,
        description: $description:expr,
        param_type: $param_type:literal,
        param_desc: $param_desc:literal,
        example: $example:expr
    ) => {
        pub(super) const $ident: ControlRow = ControlRow {
            names: $names,
            aliases: $aliases,
            reference: ReferenceEntry {
                name: $name,
                synonyms: $synonyms,
                summary: $summary,
                description: $description,
                params: &[ReferenceParam {
                    name: "value",
                    r#type: $param_type,
                    description: $param_desc,
                }],
                examples: &[$example],
                tags: &["control", "fm"],
                no_autocomplete: false,
                deprecated: false,
                origin: "rustel",
            },
        };
    };
}

macro_rules! fmh_ops {
    ($($ident:ident => $n:literal),+ $(,)?) => {
        $(
            fm_op_row!(
                $ident,
                names: &[concat!("fmh", $n), concat!("fmi", $n)],
                aliases: &[concat!("fmh", $n)],
                name: concat!("fmh", $n),
                synonyms: &[],
                summary: concat!("operator ", $n, "'s harmonicity ratio"),
                description: concat!(
                    "How operator ",
                    $n,
                    "'s frequency relates to the carrier's: 1 tracks it, 2 doubles it, 1.5 lands a fifth above, and inharmonic decimals like 1.61 read as metallic. The default is 1. Whole numbers and simple ratios sound natural; the operator must exist - a route naming it - before this has anything to bend."
                ),
                param_type: "number | Pattern",
                param_desc: "harmonicity ratio; default 1",
                example: concat!("note(\"c2 e2 g2\").s(\"sine\").fmi", $n, "0(2).fmh", $n, "(\"<1 2 1.5 1.61>\")")
            );
        )+
    };
}

macro_rules! fmi_ops {
    ($(($ident:ident, $n:literal, $prev:literal, $chain:literal)),+ $(,)?) => {
        $(
            fm_op_row!(
                $ident,
                names: &[concat!("fmi", $n), concat!("fmh", $n)],
                aliases: &[concat!("fm", $n)],
                name: concat!("fmi", $n),
                synonyms: &[concat!("fm", $n)],
                summary: concat!("how hard operator ", $n, " modulates operator ", $prev),
                description: concat!(
                    "The plain-chain route, also spelled fm",
                    $n,
                    ": operator ",
                    $n,
                    " into the one below it on the way to the carrier. The value is the modulation index - brightness - and zero or absent makes no route, which severs the chain at that link. The value is a modulation depth - an index, not hertz: the deviation it produces scales with the carrier and the source's harmonicity. A zero or absent amount makes no connection at all, and a gap severs the chain rather than being stepped over. Sixteen routes per event is the ceiling; beyond it the event is refused. The matrix bends the oscillator voices - sine, triangle, square, sawtooth, supersaw, pulse, bytebeat; samples, wavetables and the zzfx family ignore it."
                ),
                param_type: "number | Pattern",
                param_desc: "modulation index; 0 or absent = no route",
                example: concat!("note(\"c2 e2 g2\").s(\"sine\")", $chain, ".fm", $n, "(\"<0 1 4 8>\")")
            );
        )+
    };
}

macro_rules! fmenv_ops {
    ($($ident:ident => $n:literal),+ $(,)?) => {
        $(
            fm_op_row!(
                $ident,
                names: &[concat!("fmenv", $n)],
                aliases: &[concat!("fme", $n)],
                name: concat!("fmenv", $n),
                synonyms: &[concat!("fme", $n)],
                summary: concat!("the shape of operator ", $n, "'s depth envelope"),
                description: concat!(
                    "Exponential unless the value is \"lin\" or \"linear\". The envelope itself is the per-operator ADSR - fmattack",
                    $n,
                    ", fmdecay",
                    $n,
                    ", fmsustain",
                    $n,
                    ", fmrelease",
                    $n,
                    " - which exists as soon as any of the four is named."
                ),
                param_type: "string | Pattern",
                param_desc: "envelope kind; exponential unless \"lin\"",
                example: concat!(
                    "note(\"c2 e2\").s(\"sine\").fmi",
                    $n,
                    "0(3).fmdecay",
                    $n,
                    "(.2).fmsustain",
                    $n,
                    "(0).fmenv",
                    $n,
                    "(\"<exp lin>\")"
                )
            );
        )+
    };
}

macro_rules! fmwave_ops {
    ($($ident:ident => $n:literal),+ $(,)?) => {
        $(
            fm_op_row!(
                $ident,
                names: &[concat!("fmwave", $n)],
                aliases: &[],
                name: concat!("fmwave", $n),
                synonyms: &[],
                summary: concat!("operator ", $n, "'s waveform"),
                description: "The default is sine. Also accepted: triangle, square, sawtooth and the noise colours white, pink, blue, brown and crackle - a noise operator is a looping buffer with no pitch, and nothing can modulate into one. Any other name refuses the event.",
                param_type: "string | Pattern",
                param_desc: "waveform name; default \"sine\"",
                example: concat!("note(\"c2 e2\").s(\"sine\").fmi", $n, "0(3).fmwave", $n, "(\"square\")")
            );
        )+
    };
}

macro_rules! fm_adsr_ops {
    (
        full: $full:literal,
        short: $short:literal,
        summary_tail: $summary_tail:literal,
        desc_pre: $desc_pre:literal,
        desc_post: $desc_post:literal,
        param_desc: $param_desc:literal,
        example_mid: $example_mid:literal,
        example_arg: $example_arg:literal,
        [$($ident:ident => $n:literal),+ $(,)?]
    ) => {
        $(
            fm_op_row!(
                $ident,
                names: &[concat!($full, $n)],
                aliases: &[concat!($short, $n)],
                name: concat!($full, $n),
                synonyms: &[concat!($short, $n)],
                summary: concat!("operator ", $n, $summary_tail),
                description: concat!(
                    $desc_pre,
                    $n,
                    $desc_post,
                    " The per-operator depth ADSR - fmattack",
                    $n,
                    ", fmdecay",
                    $n,
                    ", fmsustain",
                    $n,
                    ", fmrelease",
                    $n,
                    " - is built the moment ANY of the four is named; left alone, the depth is flat. Base values are attack 0.001, decay 0.001, sustain 1, release 0.01, with the conditional rule: naming decay without sustain drops sustain to its 0.001 floor. Attack and decay floor at 0.001 s, release at 0.01 s, and sustain caps at 1."
                ),
                param_type: "number | Pattern",
                param_desc: $param_desc,
                example: concat!(
                    "note(\"c2 e2\").s(\"sine\").fmi",
                    $n,
                    "0(3)",
                    $example_mid,
                    ".",
                    $full,
                    $n,
                    "(",
                    $example_arg,
                    ")"
                )
            );
        )+
    };
}

pub(super) const FMH: ControlRow = ControlRow {
    names: &["fmh", "fmi"],
    aliases: &["fmh", "fmh1", "fmh1", "fmi1"],
    reference: ReferenceEntry {
        name: "fmh",
        synonyms: &[],
        summary: "FM operator 1 harmonicity ratio.",
        description: "Defaults to 1. For an oscillator operator, 2 doubles its frequency, while non-integer ratios create inharmonic sidebands. For a noise operator, harmonicity scales the outgoing modulation depth without changing the noise playback pitch. fmh2 through fmh8 address the other operators. Requires a nonzero FM route involving operator 1 and a connected path to the carrier; fmi (alias fm) supplies the direct route. The FM matrix affects basic oscillators, supersaw, pulse, bytebeat, and the live input, where it bends the playback rate of the incoming signal. Recorded samples, `gm_*` soundfonts, `wt_*` wavetables, ZZFX, sbd, standalone noise, and buses ignore it.",
        params: &[ReferenceParam {
            name: "harmonicity",
            r#type: "number | Pattern",
            description: "",
        }],
        examples: &["note(\"c e g b g e\")\n.fm(4)\n.fmh(\"<1 2 1.5 1.61>\")\n._scope()"],
        tags: &["fm", "audio"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
};

fmh_ops!(
    FMH2 => 2, FMH3 => 3, FMH4 => 4, FMH5 => 5, FMH6 => 6, FMH7 => 7, FMH8 => 8,
);

pub(super) const FMI: ControlRow = ControlRow {
    names: &["fmi", "fmh"],
    aliases: &["fm", "fm1", "fmi1", "fmh1"],
    reference: ReferenceEntry {
        name: "fmi",
        synonyms: &["fm", "fm1", "fmi1", "fmh1"],
        summary: "Modulation index from FM operator 1 into the carrier.",
        description: "The unitless index sets brightness: the frequency deviation scales with carrier frequency and operator harmonicity. Absent or 0 makes no connection. fmi2/fm2 sends operator 2 into operator 1, continuing up to operator 8; a missing link breaks the chain. Matrix routes such as fmi20 send an operator directly to another target (0 is the carrier). At most 16 nonzero routes are accepted. The FM matrix affects basic oscillators, supersaw, pulse, bytebeat, and the live input, where it bends the playback rate of the incoming signal. Recorded samples, `gm_*` soundfonts, `wt_*` wavetables, ZZFX, sbd, standalone noise, and buses ignore it.",
        params: &[ReferenceParam {
            name: "brightness",
            r#type: "number | Pattern",
            description: "modulation index",
        }],
        examples: &[
            "note(\"c e g b g e\")\n.fm(\"<0 1 2 8 32>\")\n._scope()",
            "s(\"sine\").note(\"F1\").seg(8)\n .fm(4).fm2(rand.mul(4)).fm3(saw.mul(8).slow(8))\n .fmh(1.06).fmh2(10).fmh3(0.1)",
        ],
        tags: &["fm", "audio"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
};

fmi_ops!(
    (FMI2, 2, 1, ".fm(2)"),
    (FMI3, 3, 2, ".fm(2).fm2(1)"),
    (FMI4, 4, 3, ".fm(2).fm2(1).fm3(1)"),
    (FMI5, 5, 4, ".fm(2).fm2(1).fm3(1).fm4(1)"),
    (FMI6, 6, 5, ".fm(2).fm2(1).fm3(1).fm4(1).fm5(1)"),
    (FMI7, 7, 6, ".fm(2).fm2(1).fm3(1).fm4(1).fm5(1).fm6(1)"),
    (FMI8, 8, 7, ".fm(2).fm2(1).fm3(1).fm4(1).fm5(1).fm6(1).fm7(1)"),
);

pub(super) const FMENV: ControlRow = ControlRow {
    names: &["fmenv"],
    aliases: &["fme", "fme1", "fmenv1"],
    reference: ReferenceEntry {
        name: "fmenv",
        synonyms: &["fme", "fme1", "fmenv1"],
        summary: "Curve of FM operator 1’s depth envelope.",
        description: "Defaults to exponential. lin or linear selects a linear curve; other strings keep exponential. The curve only matters after fmattack, fmdecay, fmsustain, or fmrelease creates a depth envelope; fmenv alone leaves the depth flat. Numbered forms select operators 2 through 8. Requires a nonzero FM route involving operator 1 and a connected path to the carrier; fmi (alias fm) supplies the direct route. The FM matrix affects basic oscillators, supersaw, pulse, bytebeat, and the live input, where it bends the playback rate of the incoming signal. Recorded samples, `gm_*` soundfonts, `wt_*` wavetables, ZZFX, sbd, standalone noise, and buses ignore it.",
        params: &[ReferenceParam {
            name: "type",
            r#type: "string | Pattern",
            description: "lin | exp",
        }],
        examples: &[
            "note(\"c e g b g e\")\n.fm(4)\n.fmdecay(.2)\n.fmsustain(0)\n.fmenv(\"<exp lin>\")\n._scope()",
        ],
        tags: &["fm", "envelope", "audio"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
};

fmenv_ops!(
    FMENV2 => 2, FMENV3 => 3, FMENV4 => 4, FMENV5 => 5, FMENV6 => 6, FMENV7 => 7, FMENV8 => 8,
);

pub(super) const FMATTACK: ControlRow = ControlRow {
    names: &["fmattack"],
    aliases: &["fmatt", "fmatt1", "fmattack1"],
    reference: ReferenceEntry {
        name: "fmattack",
        synonyms: &["fmatt", "fmatt1", "fmattack1"],
        summary: "FM operator 1 depth attack, in seconds.",
        description: "Time for modulation depth to rise to its peak. Naming any fmattack, fmdecay, fmsustain, or fmrelease creates operator 1’s depth envelope; with none present the depth stays flat. The rise, also one of 0.001 s, shifts the modulator against the carrier for the whole note, so the tone differs from the one with a flat depth. Omitted attack/decay default to 0.001 s and release to 0.01 s. Omitted sustain is 0.001 when decay is set, otherwise 1. Attack/decay floor at 0.001 s, release at 0.01 s, and sustain caps at 1. Numbered forms select operators 2 through 8. Requires a nonzero FM route involving operator 1 and a connected path to the carrier; fmi (alias fm) supplies the direct route. The FM matrix affects basic oscillators, supersaw, pulse, bytebeat, and the live input, where it bends the playback rate of the incoming signal. Recorded samples, `gm_*` soundfonts, `wt_*` wavetables, ZZFX, sbd, standalone noise, and buses ignore it.",
        params: &[ReferenceParam {
            name: "time",
            r#type: "number | Pattern",
            description: "attack time",
        }],
        examples: &["note(\"c e g b g e\")\n.fm(4)\n.fmattack(\"<0 .05 .1 .2>\")\n._scope()"],
        tags: &["fm", "envelope", "audio"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
};

fm_adsr_ops!(
    full: "fmattack",
    short: "fmatt",
    summary_tail: "'s depth attack",
    desc_pre: "How fast operator ",
    desc_post: "'s modulation depth opens.",
    param_desc: "attack time in seconds; floored at 0.001",
    example_mid: "",
    example_arg: "\"<0.01 0.1 0.5>\"",
    [FMATTACK2 => 2, FMATTACK3 => 3, FMATTACK4 => 4, FMATTACK5 => 5, FMATTACK6 => 6, FMATTACK7 => 7, FMATTACK8 => 8]
);

pub(super) const FMWAVE: ControlRow = ControlRow {
    names: &["fmwave"],
    aliases: &["fmwave1"],
    reference: ReferenceEntry {
        name: "fmwave",
        synonyms: &["fmwave1"],
        summary: "Waveform of FM operator 1.",
        description: "Defaults to sine. Accepts sine, triangle/tri, square, sawtooth/saw, white, pink, blue, brown, or crackle; unknown names reject an active operator. A noise operator uses a looping buffer with no pitched oscillator, and incoming FM routes do not modulate it. Numbered forms select operators 2 through 8. Requires a nonzero FM route involving operator 1 and a connected path to the carrier; fmi (alias fm) supplies the direct route. The FM matrix affects basic oscillators, supersaw, pulse, bytebeat, and the live input, where it bends the playback rate of the incoming signal. Recorded samples, `gm_*` soundfonts, `wt_*` wavetables, ZZFX, sbd, standalone noise, and buses ignore it.",
        params: &[ReferenceParam {
            name: "wave",
            r#type: "string | Pattern",
            description: "sine, triangle, square, sawtooth, white, pink, blue, brown or crackle",
        }],
        examples: &[
            "n(\"0 1 2 3\".fast(4)).scale(\"d:minor\").s(\"sine\").fmwave(\"<sine square sawtooth crackle>\").fm(4).fmh(2.01)",
            "n(\"0 1 2 3\".fast(4)).chord(\"<Dm Am F G>\").voicing().s(\"sawtooth\").fmwave(\"brown\").fm(.6)",
        ],
        tags: &["fm", "audio"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
};

fmwave_ops!(
    FMWAVE2 => 2, FMWAVE3 => 3, FMWAVE4 => 4, FMWAVE5 => 5, FMWAVE6 => 6, FMWAVE7 => 7, FMWAVE8 => 8,
);

pub(super) const FMDECAY: ControlRow = ControlRow {
    names: &["fmdecay"],
    aliases: &["fmdec", "fmdec1", "fmdecay1"],
    reference: ReferenceEntry {
        name: "fmdecay",
        synonyms: &["fmdec", "fmdec1", "fmdecay1"],
        summary: "FM operator 1 depth decay, in seconds.",
        description: "Time for modulation depth to fall from its peak to sustain. Naming any fmattack, fmdecay, fmsustain, or fmrelease creates operator 1’s depth envelope; with none present the depth stays flat. Omitted attack/decay default to 0.001 s and release to 0.01 s. Omitted sustain is 0.001 when decay is set, otherwise 1. Attack/decay floor at 0.001 s, release at 0.01 s, and sustain caps at 1. Numbered forms select operators 2 through 8. Requires a nonzero FM route involving operator 1 and a connected path to the carrier; fmi (alias fm) supplies the direct route. The FM matrix affects basic oscillators, supersaw, pulse, bytebeat, and the live input, where it bends the playback rate of the incoming signal. Recorded samples, `gm_*` soundfonts, `wt_*` wavetables, ZZFX, sbd, standalone noise, and buses ignore it.",
        params: &[ReferenceParam {
            name: "time",
            r#type: "number | Pattern",
            description: "decay time",
        }],
        examples: &[
            "note(\"c e g b g e\")\n.fm(4)\n.fmdecay(\"<.01 .05 .1 .2>\")\n.fmsustain(.4)\n._scope()",
        ],
        tags: &["fm", "envelope", "audio"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
};

fm_adsr_ops!(
    full: "fmdecay",
    short: "fmdec",
    summary_tail: "'s depth decay",
    desc_pre: "How fast operator ",
    desc_post: "'s modulation depth falls to its sustain.",
    param_desc: "decay time in seconds; floored at 0.001",
    example_mid: "",
    example_arg: "\"<0.01 0.1 0.3>\"",
    [FMDECAY2 => 2, FMDECAY3 => 3, FMDECAY4 => 4, FMDECAY5 => 5, FMDECAY6 => 6, FMDECAY7 => 7, FMDECAY8 => 8]
);

pub(super) const FMSUSTAIN: ControlRow = ControlRow {
    names: &["fmsustain"],
    aliases: &["fmsus", "fmsus1", "fmsustain1"],
    reference: ReferenceEntry {
        name: "fmsustain",
        synonyms: &["fmsus", "fmsus1", "fmsustain1"],
        summary: "FM operator 1 sustain depth as a fraction of its peak.",
        description: "A unitless sustain multiplier, normally 0..1. Naming any fmattack, fmdecay, fmsustain, or fmrelease creates operator 1’s depth envelope; with none present the depth stays flat. Omitted attack/decay default to 0.001 s and release to 0.01 s. Omitted sustain is 0.001 when decay is set, otherwise 1. Attack/decay floor at 0.001 s, release at 0.01 s, and sustain caps at 1. Numbered forms select operators 2 through 8. Requires a nonzero FM route involving operator 1 and a connected path to the carrier; fmi (alias fm) supplies the direct route. The FM matrix affects basic oscillators, supersaw, pulse, bytebeat, and the live input, where it bends the playback rate of the incoming signal. Recorded samples, `gm_*` soundfonts, `wt_*` wavetables, ZZFX, sbd, standalone noise, and buses ignore it.",
        params: &[ReferenceParam {
            name: "level",
            r#type: "number | Pattern",
            description: "sustain level",
        }],
        examples: &[
            "note(\"c e g b g e\")\n.fm(4)\n.fmdecay(.1)\n.fmsustain(\"<1 .75 .5 0>\")\n._scope()",
        ],
        tags: &["fm", "envelope", "audio"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
};

fm_adsr_ops!(
    full: "fmsustain",
    short: "fmsus",
    summary_tail: "'s depth sustain",
    desc_pre: "The level operator ",
    desc_post: "'s modulation depth holds at.",
    param_desc: "sustain level 0..1; capped at 1",
    example_mid: "",
    example_arg: "\"<0.1 0.5 1>\"",
    [FMSUSTAIN2 => 2, FMSUSTAIN3 => 3, FMSUSTAIN4 => 4, FMSUSTAIN5 => 5, FMSUSTAIN6 => 6, FMSUSTAIN7 => 7, FMSUSTAIN8 => 8]
);

pub(super) const FMRELEASE: ControlRow = ControlRow {
    names: &["fmrelease"],
    aliases: &["fmrel", "fmrel1", "fmrelease1"],
    reference: ReferenceEntry {
        name: "fmrelease",
        synonyms: &["fmrel", "fmrel1", "fmrelease1"],
        summary: "FM operator 1 depth release, in seconds.",
        description: "Time for modulation depth to fall after the note ends. Naming any fmattack, fmdecay, fmsustain, or fmrelease creates operator 1’s depth envelope; with none present the depth stays flat. Omitted attack/decay default to 0.001 s and release to 0.01 s. Omitted sustain is 0.001 when decay is set, otherwise 1. Attack/decay floor at 0.001 s, release at 0.01 s, and sustain caps at 1. Numbered forms select operators 2 through 8. Requires a nonzero FM route involving operator 1 and a connected path to the carrier; fmi (alias fm) supplies the direct route. The FM matrix affects basic oscillators, supersaw, pulse, bytebeat, and the live input, where it bends the playback rate of the incoming signal. Recorded samples, `gm_*` soundfonts, `wt_*` wavetables, ZZFX, sbd, standalone noise, and buses ignore it.",
        params: &[ReferenceParam {
            name: "time",
            r#type: "number | Pattern",
            description: "release time",
        }],
        examples: &[],
        tags: &["fm", "envelope", "audio"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
};

fm_adsr_ops!(
    full: "fmrelease",
    short: "fmrel",
    summary_tail: "'s depth release",
    desc_pre: "How operator ",
    desc_post: "'s modulation depth lets go at the note's end.",
    param_desc: "release time in seconds; floored at 0.01",
    example_mid: ".release(.5)",
    example_arg: "\"<0.05 0.2 0.5>\"",
    [FMRELEASE2 => 2, FMRELEASE3 => 3, FMRELEASE4 => 4, FMRELEASE5 => 5, FMRELEASE6 => 6, FMRELEASE7 => 7, FMRELEASE8 => 8]
);
