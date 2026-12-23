//! Instrument and device routing for Csound, MIDI, OSC, serial and sysex.
//!
//! Documentation text from the Strudel project (AGPL-3.0-or-later),
//! https://strudel.cc, where an entry carries upstream's words; entries this
//! port wrote itself say so in their own words.

use super::{DeclaredIn, FunctionArgument, JoinKind, Registration, Registry, add, arg_text};
use crate::Value;
use crate::combinators as c;
use std::sync::Arc;

const SERIAL: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "serial",
    synonyms: &[],
    summary: "send the pattern to a serial device",
    description: "Configuration, not a pattern: it marks the events for the named serial port at the given baud, with optional CRC and short IDs, and the serial bridge does the sending. A baud that is not finite and positive falls back to 115200; a port no score names is \"default\".",
    params: &[
        crate::reference::ReferenceParam {
            name: "baud",
            r#type: "number",
            description: "baud rate; default 115200",
        },
        crate::reference::ReferenceParam {
            name: "sendCrc",
            r#type: "boolean",
            description: "append a CRC to the message",
        },
        crate::reference::ReferenceParam {
            name: "shortIds",
            r#type: "boolean",
            description: "use short component IDs",
        },
        crate::reference::ReferenceParam {
            name: "port",
            r#type: "string",
            description: "the serial port name; default \"default\"",
        },
    ],
    examples: &["note(\"c e g\").serial(9600)"],
    tags: &["io", "serial"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

const MIDI: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "midi",
    synonyms: &[],
    summary: "MIDI output: Opens a MIDI output port.",
    description: "MIDI output: Opens a MIDI output port.",
    params: &[
        crate::reference::ReferenceParam {
            name: "midiport",
            r#type: "midiout | number",
            description: "MIDI device name or index defaulting to 0",
        },
        crate::reference::ReferenceParam {
            name: "options",
            r#type: "object",
            description: "Additional MIDI configuration options",
        },
    ],
    examples: &[
        "note(\"c4\").midichan(1).midi('IAC Driver Bus 1')",
        "note(\"c4*4\").ccn(74).ccv(\"0 0.3 0.6 1\").midi('IAC Driver Bus 1', { isController: true, latencyMs: 50 })",
    ],
    tags: &["external_io"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

const OSC: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "osc",
    synonyms: &[],
    summary: "send the pattern to SuperDirt over OSC",
    description: "Marks every event for the OSC output on the given port; with no argument the port is 57120. A port that is not a finite whole number between 0 and 65536 falls back to the default. An oscport set on a hap itself wins - osc() keeps rather than overwrites it. The port is routing, not music: it does not travel down the wire.",
    params: &[crate::reference::ReferenceParam {
        name: "port",
        r#type: "number",
        description: "destination UDP port; default 57120",
    }],
    examples: &["s(\"bd sd\").osc()"],
    tags: &["io", "osc"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

const SUPERDIRT: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "superdirt",
    synonyms: &[],
    summary: "SuperDirt (OSC): send events to SuperDirt with mid-note control bus updates",
    description: "Routes the pattern directly to SuperDirt over UDP instead of local audio. Note onsets send /dirt/play to oscport (default 57120), while sdbus() controls send /c_set updates to SuperCollider scsynth on port 57110 (or the optional busPort argument) both at note onset and whenever the bus value changes during the note. Requires SuperDirt and scsynth listening on the target host.",
    params: &[
        crate::reference::ReferenceParam {
            name: "port",
            r#type: "number",
            description: "SuperDirt UDP port; default 57120",
        },
        crate::reference::ReferenceParam {
            name: "busPort",
            r#type: "number",
            description: "scsynth control bus UDP port; default 57110",
        },
    ],
    examples: &["s(\"bd\").slow(2).sdbus(0, \"lpf\", \"200 800 2000 400\").superdirt()"],
    tags: &["superdirt", "osc"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

const SDBUS: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "sdbus",
    synonyms: &[],
    summary: "SuperDirt (OSC): bind an effect control to a SuperCollider control bus",
    description: "Sets a SuperDirt effect control to a SuperCollider control bus reference (c0, c1, ...) and attaches the bus value pattern so superdirt() sends /c_set updates during sustaining notes. Requires SuperDirt and scsynth listening on the target host.",
    params: &[
        crate::reference::ReferenceParam {
            name: "busid",
            r#type: "number | Pattern",
            description: "SuperCollider control bus index (0, 1, ...)",
        },
        crate::reference::ReferenceParam {
            name: "control",
            r#type: "string | Pattern",
            description: "SuperDirt control name such as 'lpf', 'room', or 'speed'",
        },
        crate::reference::ReferenceParam {
            name: "value",
            r#type: "number | Pattern",
            description: "value pattern or continuous signal sent via /c_set",
        },
    ],
    examples: &[
        "s(\"sawtooth\").note(\"c2\").slow(2).sdbus(0, \"lpf\", \"300 1200 2400 600\").superdirt()",
    ],
    tags: &["superdirt", "osc"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

const SYSEX: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "sysex",
    synonyms: &[],
    summary: "MIDI sysex: a SysEx message, its identifier and data. SysEx is not sent yet.",
    description: "MIDI sysex: a SysEx message, its identifier and data. SysEx is not sent yet.",
    params: &[
        crate::reference::ReferenceParam {
            name: "id",
            r#type: "number | Pattern",
            description: "Sysex ID",
        },
        crate::reference::ReferenceParam {
            name: "data",
            r#type: "number | Pattern",
            description: "Sysex data",
        },
    ],
    examples: &["note(\"c4\").sysex([\"0x77\", \"0x01:0x02:0x03:0x04\"]).midichan(1).midi()"],
    tags: &["external_io", "midi"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

const CSOUND: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "csound",
    synonyms: &[],
    summary: "play a Csound instrument with frequency and gain",
    description: "Sends each note to a Csound instrument. Requires double-precision Csound 6.18 or a later 6.x release and --allow-csound. p3 is duration in seconds, p4 is rounded frequency in Hz, p5 is gain times 0.2 with a default of 0.16, and p6 contains slash-separated controls. The default instrument is triangle. Instrument names can be patterned.",
    params: &[crate::reference::ReferenceParam {
        name: "instrument",
        r#type: "string | Pattern",
        description: "Csound instrument name. Defaults to triangle.",
    }],
    examples: &["note(\"c3 e3 g3\").csound('triangle')"],
    tags: &["csound", "audio"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

const CSOUNDM: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "csoundm",
    synonyms: &[],
    summary: "play a Csound instrument with MIDI pitch and velocity",
    description: "Sends each note to a named or numbered Csound instrument. Requires double-precision Csound 6.18 or a later 6.x release and --allow-csound. p3 is duration in seconds, p4 is fractional MIDI pitch, p5 is 127 times gain times velocity, and p6 contains slash-separated controls. Gain defaults to 1 and velocity to 0.9. Fractional instrument numbers are supported.",
    params: &[crate::reference::ReferenceParam {
        name: "instrument",
        r#type: "string | number | Pattern",
        description: "Csound instrument name or number.",
    }],
    examples: &[
        "loadCSound(`instr MidiTone\n aout oscili p5 / 127, cpsmidinn(p4)\n outs aout, aout\nendin`)\nnote(\"c3 e3 g3\").csoundm('MidiTone')",
    ],
    tags: &["csound", "audio"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

const SCSYNTH: crate::reference::ReferenceEntry = crate::reference::ReferenceEntry {
    name: "scsynth",
    synonyms: &[],
    summary: "play an inline SuperCollider SynthDef",
    description: "Routes each event to a native SuperCollider SynthDef defined in the score with supercollider`...`. Maps note/freq, gain/amp, pan, duration, and matching SynthDef controls (such as lpf/cutoff, lpq/rq, attack, decay, release) directly to the native DSP engine.",
    params: &[crate::reference::ReferenceParam {
        name: "instrument",
        r#type: "string | Pattern",
        description: "SuperCollider SynthDef name. Defaults to default.",
    }],
    examples: &[
        "scd`SynthDef(\\sawtooth, { |out=0, freq=220, amp=0.25, cutoff=1200|\n  var env = EnvGen.kr(Env.perc(0.005, 0.25), doneAction: 2);\n  Out.ar(out, Pan2.ar(RLPF.ar(Saw.ar(freq), cutoff, 0.25) * env * amp, 0));\n}).add;`\nnote(\"c2 eb2 f2 g2\").scsynth(\"sawtooth\")",
    ],
    tags: &["audio", "supercollider"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}
.linked();

pub(super) fn register(r: &mut Registry) {
    add(
        r,
        &["csound"],
        CSOUND,
        2,
        false,
        crate::native_combinator!(|args, pat| c::csound(
            &pat,
            args.first().unwrap_or(&Value::Undefined),
            false
        )),
    );
    add(
        r,
        &["csoundm"],
        CSOUNDM,
        2,
        false,
        crate::native_combinator!(|args, pat| c::csound(
            &pat,
            args.first().unwrap_or(&Value::Undefined),
            true
        )),
    );
    add(
        r,
        &["scsynth"],
        SCSYNTH,
        2,
        false,
        crate::native_combinator!(|args, pat| c::scsynth(
            &pat,
            args.first().unwrap_or(&Value::Undefined),
        )),
    );

    // Configuration, not a pattern: the same reasoning as `.midi()`.
    r.register(Registration {
        names: vec![Arc::from("serial")],
        reference: SERIAL,
        declared_in: DeclaredIn::PatternModule,
        function_argument: FunctionArgument::None,
        arity: 5,
        patternify: false,
        preserve_steps: false,
        join: JoinKind::Inner,
        func: crate::native_combinator!(|args, pat| {
            let baud = match args.first() {
                Some(Value::F64(baud)) if baud.is_finite() && *baud > 0.0 => *baud,
                _ => 115_200.0,
            };
            let truthy = |index: usize| {
                matches!(args.get(index), Some(Value::Bool(true)))
                    || matches!(args.get(index), Some(Value::F64(value)) if *value != 0.0)
            };
            let port = match args.get(3) {
                Some(Value::Str(name)) => name.to_string(),
                _ => "default".to_string(),
            };
            c::serial(&pat, baud, truthy(1), truthy(2), &port)
        }),
    });

    // Registered directly rather than through `add_fn`, which hardcodes
    // `patternify: true`. A patternified argument turns the port NAME into
    // mini-notation, so "IAC Driver Bus 1" becomes four haps whose first is
    // "IAC"; `.midi()` takes its port as configuration instead.
    r.register(Registration {
        names: vec![Arc::from("midi")],
        reference: MIDI,
        declared_in: DeclaredIn::PatternModule,
        function_argument: FunctionArgument::None,
        arity: 2,
        patternify: false,
        preserve_steps: false,
        join: JoinKind::Inner,
        func: crate::native_combinator!(|args, pat| c::midi(
            &pat,
            &arg_text(args, 0),
            args.get(1).unwrap_or(&Value::Undefined)
        )),
    });

    // Same reasoning as `.midi()`: the destination is configuration, not a
    // pattern, so it must not be patternified into mini-notation.
    r.register(Registration {
        names: vec![Arc::from("osc")],
        reference: OSC,
        declared_in: DeclaredIn::PatternModule,
        function_argument: FunctionArgument::None,
        arity: 2,
        patternify: false,
        preserve_steps: false,
        join: JoinKind::Inner,
        func: crate::native_combinator!(|args, pat| {
            // A wire port is a whole number: a fraction is not a port the
            // bridge could route, so it falls back to the default like every
            // other unusable argument rather than being silently dropped
            // downstream.
            let port = match args.first() {
                Some(Value::F64(port))
                    if port.is_finite()
                        && port.fract() == 0.0
                        && *port > 0.0
                        && *port < 65536.0 =>
                {
                    *port
                }
                _ => 57120.0,
            };
            c::osc(&pat, port)
        }),
    });

    r.register(Registration {
        names: vec![Arc::from("superdirt")],
        reference: SUPERDIRT,
        declared_in: DeclaredIn::PatternModule,
        function_argument: FunctionArgument::None,
        arity: 3,
        patternify: false,
        preserve_steps: false,
        join: JoinKind::Inner,
        func: crate::native_combinator!(|args, pat| {
            let valid_port = |arg: Option<&Value>| match arg {
                Some(Value::F64(port))
                    if port.is_finite()
                        && port.fract() == 0.0
                        && *port > 0.0
                        && *port < 65536.0 =>
                {
                    Some(*port)
                }
                _ => None,
            };
            let port = valid_port(args.first()).unwrap_or(57120.0);
            let bus_port = valid_port(args.get(1));
            c::superdirt(&pat, port, bus_port)
        }),
    });

    add(
        r,
        &["sdbus"],
        SDBUS,
        4,
        false,
        crate::native_combinator!(|args, pat| c::sdbus(
            &pat,
            args.first().unwrap_or(&Value::Undefined),
            args.get(1).unwrap_or(&Value::Undefined),
            args.get(2).unwrap_or(&Value::Undefined),
        )),
    );

    add(
        r,
        &["sysex"],
        SYSEX,
        2,
        false,
        crate::native_combinator!(|args, pat| c::sysex(
            &pat,
            args.first().unwrap_or(&Value::Undefined)
        )),
    );
}
