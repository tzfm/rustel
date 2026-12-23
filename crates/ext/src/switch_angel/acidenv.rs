use rustel_core::Value;
use rustel_core::compose::ComposeOp;
use rustel_core::ops::PatOps;
use rustel_core::reference::{ReferenceEntry, ReferenceParam};
use rustel_core::register::{DeclaredIn, Registry, add_in};

use super::ORIGIN;
use super::shared::{binary_in, control, scalar};

pub(super) const REFERENCE: ReferenceEntry = ReferenceEntry {
    name: "acidenv",
    synonyms: &[],
    summary: "an acid low-pass envelope, opened by x",
    description: "Switch Angel's acid filter in one call: a resonant low-pass at 100 Hz whose envelope opens by x times nine, with a short sustain and decay - pat.lpf(100).lpenv(x * 9).lps(.2).lpd(.12).lpq(2). Hand it a slider and the filter follows your hand.",
    params: &[ReferenceParam {
        name: "x",
        r#type: "number | Pattern",
        description: "how far the envelope opens; 0 to 1 suits a slider.",
    }],
    examples: &["n(\"<0 4 0 9 7>*16\").scale(\"g:minor\").s(\"sawtooth\").acidenv(slider(0.45))"],
    tags: &["switch angel", "filter"],
    no_autocomplete: false,
    deprecated: false,
    origin: "switch angel",
}
.linked();

fn apply<P: PatOps>(amount: &P, pattern: &P) -> P {
    let opened = binary_in(amount, &scalar(Value::F64(9.0)), ComposeOp::Mul);
    let mut output = control(pattern, "lpenv", &opened);
    for (name, value) in [
        ("cutoff", 100.0),
        ("lpsustain", 0.2),
        ("lpdecay", 0.12),
        ("resonance", 2.0),
    ] {
        output = control(&output, name, &scalar(Value::F64(value)));
    }
    output
}

pub(super) fn install(registry: &mut Registry) {
    add_in(
        registry,
        DeclaredIn::Extension(ORIGIN),
        &["acidenv"],
        REFERENCE,
        2,
        false,
        rustel_core::native_patterned_combinator!(|args, pattern| {
            let Some(amount) = args.first() else {
                return PatOps::pat_silence();
            };
            apply(amount, &pattern)
        }),
    );
}
