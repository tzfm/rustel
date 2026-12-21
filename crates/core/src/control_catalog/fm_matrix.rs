use super::{ControlRow, ReferenceEntry, ReferenceParam};

macro_rules! fmi_row {
    (
        $ident:ident,
        $s:literal,
        $d:literal,
        $summary:expr,
        $description:expr,
        $param_desc:expr,
        $example:expr
    ) => {
        pub(super) const $ident: ControlRow = ControlRow {
            names: &[concat!("fmi", $s, $d)],
            aliases: &[concat!("fm", $s, $d)],
            reference: ReferenceEntry {
                name: concat!("fmi", $s, $d),
                synonyms: &[concat!("fm", $s, $d)],
                summary: $summary,
                description: $description,
                params: &[ReferenceParam {
                    name: "value",
                    r#type: "number | Pattern",
                    description: $param_desc,
                }],
                examples: &[$example],
                tags: &["control", "fm", "fm_matrix"],
                no_autocomplete: false,
                deprecated: false,
                origin: "rustel",
            },
        };
    };
}

macro_rules! fmi_active {
    (
        $ident:ident,
        $s:literal,
        $d:literal,
        $summary:expr,
        [$($lead:literal),+],
        $example:expr
    ) => {
        fmi_row!(
            $ident,
            $s,
            $d,
            $summary,
            concat!(
                $($lead),+,
                " The value is a modulation depth - an index, not hertz: the deviation it produces scales with the carrier and the source's harmonicity. A zero or absent amount makes no connection at all, and a gap severs the chain rather than being stepped over. Sixteen routes per event is the ceiling; beyond it the event is refused. The matrix bends the oscillator voices - sine, triangle, square, sawtooth, supersaw, pulse, bytebeat; samples, wavetables and the zzfx family ignore it."
            ),
            "modulation index; 0 or absent = no route",
            $example
        );
    };
}

macro_rules! fmi_zero {
    ($($ident:ident => $d:literal),+ $(,)?) => {
        $(
            fmi_row!(
                $ident,
                0,
                $d,
                "a matrix slot with source 0 - pinned surface, read nowhere",
                "The FM resolver walks sources 1..8: there is no operator 0 to send from, so the fmi0X spellings are accepted but never read. The value rides the event and leaves the engine through .osc(), and a midimaps entry can turn it into a CC; natively it is silent.",
                "modulation depth; never applied",
                concat!("s(\"sine\").fmi0", $d, "(1)")
            );
        )+
    };
}

macro_rules! fmi_diag {
    ($(($ident:ident, $s:literal, $d:literal, $target:literal, $short:literal, $example:literal)),+ $(,)?) => {
        $(
            fmi_active!(
                $ident,
                $s,
                $d,
                concat!("operator ", $s, " into ", $target, " - spelled ", $short, " here"),
                [
                    "This cell is the diagonal the resolver reads under the short spelling ",
                    $short,
                    ": operator 1 is unsuffixed throughout, so the fmi",
                    $s,
                    $d,
                    " form is pinned for surface compatibility but never read. The behaviour is the ",
                    $short,
                    " entry's."
                ],
                $example
            );
        )+
    };
}

macro_rules! fmi_carrier {
    ($($ident:ident => $s:literal),+ $(,)?) => {
        $(
            fmi_active!(
                $ident,
                $s,
                0,
                concat!("sends operator ", $s, " into the carrier's frequency"),
                [
                    "One cell of the FM matrix: the modulation operator ",
                    $s,
                    " bends the carrier's frequency. An operator is built the first time any route names it at either end."
                ],
                concat!("note(\"c2 e2\").s(\"sine\").fmi", $s, "0(\"<0 1 4>\")")
            );
        )+
    };
}

macro_rules! fmi_feedback {
    ($(($ident:ident, $n:literal, $tail:literal)),+ $(,)?) => {
        $(
            fmi_active!(
                $ident,
                $n,
                $n,
                concat!("sends operator ", $n, " into operator ", $n, " - itself, as feedback"),
                [
                    "One cell of the FM matrix: the modulation operator ",
                    $n,
                    " bends operator ",
                    $n,
                    " - itself, as feedback. An operator is built the first time any route names it at either end."
                ],
                concat!("note(\"c2 e2\").s(\"sine\").fmi", $n, $n, "(\"<0 1 4>\")", $tail)
            );
        )+
    };
}

macro_rules! fmi_route_to1 {
    ($($ident:ident => $s:literal),+ $(,)?) => {
        $(
            fmi_active!(
                $ident,
                $s,
                1,
                concat!("sends operator ", $s, " into operator 1"),
                [
                    "One cell of the FM matrix: the modulation operator ",
                    $s,
                    " bends operator 1. An operator is built the first time any route names it at either end."
                ],
                concat!("note(\"c2 e2\").s(\"sine\").fmi", $s, "1(\"<0 1 4>\").fm(.8)")
            );
        )+
    };
}

macro_rules! fmi_route {
    ($(($ident:ident, $s:literal, $d:literal)),+ $(,)?) => {
        $(
            fmi_active!(
                $ident,
                $s,
                $d,
                concat!("sends operator ", $s, " into operator ", $d),
                [
                    "One cell of the FM matrix: the modulation operator ",
                    $s,
                    " bends operator ",
                    $d,
                    ". An operator is built the first time any route names it at either end."
                ],
                concat!("note(\"c2 e2\").s(\"sine\").fmi", $s, $d, "(\"<0 1 4>\").fmi", $d, "0(.8)")
            );
        )+
    };
}

fmi_zero!(
    FMI00 => 0, FMI01 => 1, FMI02 => 2, FMI03 => 3, FMI04 => 4,
    FMI05 => 5, FMI06 => 6, FMI07 => 7, FMI08 => 8,
);

fmi_diag!(
    (FMI10, 1, 0, "the carrier", "fmi", "note(\"c2 e2\").s(\"sine\").fmi(\"<0 2 4 8>\")"),
    (FMI21, 2, 1, "operator 1", "fmi2", "note(\"c2 e2\").s(\"sine\").fm(2).fmi2(\"<0 2 4 8>\")"),
    (FMI32, 3, 2, "operator 2", "fmi3", "note(\"c2 e2\").s(\"sine\").fm(2).fm2(1).fmi3(\"<0 2 4 8>\")"),
    (FMI43, 4, 3, "operator 3", "fmi4", "note(\"c2 e2\").s(\"sine\").fm(2).fm2(1).fm3(1).fmi4(\"<0 2 4 8>\")"),
    (FMI54, 5, 4, "operator 4", "fmi5", "note(\"c2 e2\").s(\"sine\").fm(2).fm2(1).fm3(1).fm4(1).fmi5(\"<0 2 4 8>\")"),
    (FMI65, 6, 5, "operator 5", "fmi6", "note(\"c2 e2\").s(\"sine\").fm(2).fm2(1).fm3(1).fm4(1).fm5(1).fmi6(\"<0 2 4 8>\")"),
    (FMI76, 7, 6, "operator 6", "fmi7", "note(\"c2 e2\").s(\"sine\").fm(2).fm2(1).fm3(1).fm4(1).fm5(1).fm6(1).fmi7(\"<0 2 4 8>\")"),
    (FMI87, 8, 7, "operator 7", "fmi8", "note(\"c2 e2\").s(\"sine\").fm(2).fm2(1).fm3(1).fm4(1).fm5(1).fm6(1).fm7(1).fmi8(\"<0 2 4 8>\")"),
);

fmi_carrier!(
    FMI20 => 2, FMI30 => 3, FMI40 => 4, FMI50 => 5, FMI60 => 6, FMI70 => 7, FMI80 => 8,
);

fmi_feedback!(
    (FMI11, 1, ".fm(.8)"),
    (FMI22, 2, ".fmi20(.8)"),
    (FMI33, 3, ".fmi30(.8)"),
    (FMI44, 4, ".fmi40(.8)"),
    (FMI55, 5, ".fmi50(.8)"),
    (FMI66, 6, ".fmi60(.8)"),
    (FMI77, 7, ".fmi70(.8)"),
    (FMI88, 8, ".fmi80(.8)"),
);

fmi_route_to1!(
    FMI31 => 3, FMI41 => 4, FMI51 => 5, FMI61 => 6, FMI71 => 7, FMI81 => 8,
);

fmi_route!(
    (FMI12, 1, 2), (FMI13, 1, 3), (FMI14, 1, 4), (FMI15, 1, 5), (FMI16, 1, 6), (FMI17, 1, 7), (FMI18, 1, 8),
    (FMI23, 2, 3), (FMI24, 2, 4), (FMI25, 2, 5), (FMI26, 2, 6), (FMI27, 2, 7), (FMI28, 2, 8),
    (FMI34, 3, 4), (FMI35, 3, 5), (FMI36, 3, 6), (FMI37, 3, 7), (FMI38, 3, 8),
    (FMI42, 4, 2), (FMI45, 4, 5), (FMI46, 4, 6), (FMI47, 4, 7), (FMI48, 4, 8),
    (FMI52, 5, 2), (FMI53, 5, 3), (FMI56, 5, 6), (FMI57, 5, 7), (FMI58, 5, 8),
    (FMI62, 6, 2), (FMI63, 6, 3), (FMI64, 6, 4), (FMI67, 6, 7), (FMI68, 6, 8),
    (FMI72, 7, 2), (FMI73, 7, 3), (FMI74, 7, 4), (FMI75, 7, 5), (FMI78, 7, 8),
    (FMI82, 8, 2), (FMI83, 8, 3), (FMI84, 8, 4), (FMI85, 8, 5), (FMI86, 8, 6),
);
