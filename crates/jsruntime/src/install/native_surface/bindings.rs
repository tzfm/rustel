use super::{callbacks::*, composition::*, controls::*, modulation::*, patterns::*, values::*, *};
use rustel_core::reference::{ReferenceEntry, ReferenceParam};

/// The one parameter of every callback form of a join.
pub(crate) const BIND_FUNC: &[ReferenceParam] = &[ReferenceParam {
    name: "func",
    r#type: "Function",
    description: "receives each value, returns a value or a pattern.",
}];

/// Compatibility methods that leave the pattern unchanged.
const OUTPUT_PASSTHROUGHS: ReferenceEntry = ReferenceEntry {
    name: "webaudio",
    synonyms: &["tone", "webdirt", "wave", "dough"],
    summary: "These browser output methods are not supported in Rustel.",
    description: "Each method returns the pattern unchanged. It does not select a browser output.",
    params: &[],
    examples: &[],
    tags: &["rustel", "external_io"],
    no_autocomplete: true,
    deprecated: false,
    origin: "rustel",
};

/// Reference entries for the methods and setup calls installed below.
pub(crate) const REFERENCE_ENTRIES: &[ReferenceEntry] = &[
    ReferenceEntry {
        name: "bind",
        synonyms: &[],
        summary: "map each value through a function, and join the patterns it returns",
        description: "Applies fmap, then join. The callback receives each value and may return a pattern. The result is flattened using the intersection of the inner and outer events' full spans. innerBind, outerBind and squeezeBind use their corresponding join methods.",
        params: BIND_FUNC,
        examples: &[],
        tags: &["functional", "bind"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    ReferenceEntry {
        name: "innerBind",
        synonyms: &[],
        summary: "map each value through a function, keeping the returned patterns' timing",
        description: "fmap followed by innerJoin: the function may return a pattern, and the patterns it returns set the timing of the flattened result.",
        params: BIND_FUNC,
        examples: &[],
        tags: &["functional", "bind"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    ReferenceEntry {
        name: "outerBind",
        synonyms: &[],
        summary: "map each value through a function, keeping the receiver's timing",
        description: "fmap followed by outerJoin: the function may return a pattern, and the outer pattern sets the timing of the flattened result.",
        params: BIND_FUNC,
        examples: &[],
        tags: &["functional", "bind"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    ReferenceEntry {
        name: "squeezeBind",
        synonyms: &[],
        summary: "map each value through a function, squeezing each returned pattern into its event",
        description: "Applies fmap, then squeezeJoin: one cycle of each returned pattern fits inside its corresponding outer event.",
        params: BIND_FUNC,
        examples: &[],
        tags: &["functional", "bind"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    OUTPUT_PASSTHROUGHS,
    ReferenceEntry {
        name: "registerSynthSounds",
        synonyms: &[],
        summary: "Native synths are available without registration.",
        description: "Accepted for compatibility; this call does not register additional synths.",
        params: &[],
        examples: &[],
        tags: &["rustel", "samples"],
        no_autocomplete: true,
        deprecated: false,
        origin: "rustel",
    },
    ReferenceEntry {
        name: "talkit",
        synonyms: &[],
        summary: "Speak the text through the built-in speech synthesizer.",
        description: "Speak the text instead of playing a sample or a synth. Single quotes speak one phrase per cycle, spaces and punctuation included: `talkit('hello there, how are you?')`. Double quotes are mini-notation, one word per event: `talkit(\"my name is skrillex\")`. An array plays its phrases one after another in the cycle.\n\nThe second argument sets the voice: `talkit('hola', { personality: \"little-robot\", language: \"es\" })`. The keys are personality (`v`), pitch (`p`) 50 to 500 Hz, speed (`s`) 50 to 400, quality (`q`), effort (`e`) and language (`l`), each itself a pattern.\n\nA note sets the pitch the voice starts on: `note(\"c3 e3 g3\").talkit('la')` sings three notes. An explicit `pitch` outranks the note. The ordinary controls apply as to a sample.",
        params: &[
            ReferenceParam {
                name: "text",
                r#type: "string | Pattern",
                description: "the words to speak: one phrase in single quotes, one word per event in double quotes",
            },
            ReferenceParam {
                name: "config",
                r#type: "Object",
                description: "voice settings by name: personality, pitch, speed, quality, effort, language.",
            },
            ReferenceParam {
                name: "config.personality",
                r#type: "string | Pattern",
                description: "a named voice that sets pitch, speed, quality and effort at once. Alias: v",
            },
            ReferenceParam {
                name: "config.pitch",
                r#type: "number | Pattern",
                description: "the pitch the voice starts on, 50 to 500 Hz. Alias: p",
            },
            ReferenceParam {
                name: "config.speed",
                r#type: "number | Pattern",
                description: "how fast the voice speaks, 50 to 400, 150 nominal. Alias: s",
            },
            ReferenceParam {
                name: "config.quality",
                r#type: "string | Pattern",
                description: "natural, monotone or sung. Alias: q",
            },
            ReferenceParam {
                name: "config.effort",
                r#type: "string | Pattern",
                description: "normal, breathy or whispered. Alias: e",
            },
            ReferenceParam {
                name: "config.language",
                r#type: "string | Pattern",
                description: "english or spanish. Alias: l",
            },
        ],
        examples: &[
            "$: talkit('hello there').slow(2)",
            "$: talkit(\"my name is skrillex\")",
            "$: talkit('hola mundo', { personality: \"little-robot\", language: \"es\" })",
            "$: talkit(['question?', 'answer.'], { effort: \"whispered\" })",
            "$: note(\"c3 e3 g3 c4\").talkit('la', { v: \"singing-boy\", q: \"monotone\" })",
        ],
        tags: &["audio", "samples", "experimental"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    ReferenceEntry {
        name: "speak",
        synonyms: &[],
        summary: "Speak each text event in the pattern through the built-in speech synthesizer.",
        description: "Speaks each event's text natively through `talkit`. `lang` picks English (`en`) or Spanish (`es`), falling back to English for other codes. `voice` picks a `talkit` personality by index or name. Audio controls such as `room`, `delay`, `lpf`, and `gain` apply to the spoken output.",
        params: &[
            ReferenceParam {
                name: "lang",
                r#type: "string | Pattern",
                description: "language code, such as 'en' or 'es'",
            },
            ReferenceParam {
                name: "voice",
                r#type: "number | string | Pattern",
                description: "voice index (rotates through built-in talkit personalities) or personality name",
            },
        ],
        examples: &[
            "$: \"hello world from rustel\".slow(2).speak(\"en\", 0)",
            "$: cat(\"one\", \"two\", \"three\", \"four\").speak(\"en\", \"<0 1 2 3>\")",
        ],
        tags: &["audio", "samples"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    ReferenceEntry {
        name: "loadSoundfont",
        synonyms: &[],
        summary: "Loads a custom SoundFont 2 (.sf2) file for playback with `.soundfont()`.",
        description: "Fetches or reads a SoundFont 2 (`.sf2`) file from a host-permitted sample source (`ScoreSampleAccess`), decodes its presets and zones, and resolves to `{ presets: [{ header: { name, preset, bank } }, ...] }`.",
        params: &[ReferenceParam {
            name: "url",
            r#type: "string",
            description: "URL or local path (`local:...`) of the `.sf2` soundfont file",
        }],
        examples: &[],
        tags: &["samples", "audio"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    ReferenceEntry {
        name: "soundfont",
        synonyms: &[],
        summary: "Plays notes using a custom SoundFont 2 (.sf2) loaded with `loadSoundfont()`.",
        description: "Selects a preset (default `0`, wrapping modulo `sf.presets.length`) from a soundfont object returned by `await loadSoundfont(url)`. Supports patterned preset indices such as `.soundfont(sf, \"<0 1>\")`.",
        params: &[
            ReferenceParam {
                name: "sf",
                r#type: "Object",
                description: "soundfont object returned by `await loadSoundfont(url)`",
            },
            ReferenceParam {
                name: "n",
                r#type: "number | Pattern",
                description: "preset index within `sf.presets` (defaults to 0)",
            },
        ],
        examples: &[],
        tags: &["samples", "audio"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
];

fn define_method<'js>(
    proto: &rquickjs::Object<'js>,
    name: &str,
    function: Function<'js>,
) -> Result<(), String> {
    let (function_name, length) = match name {
        "hush" => ("", 0),
        "splitQueries" => ("value", 0),
        "bind" | "outerBind" | "innerBind" | "squeezeBind" | "appLeft" | "appRight" | "appBoth" => {
            ("", 1)
        }
        "piano" | "choose" | "choose2" | "sortHapsByPart" | "discreteOnly" | "onsetsOnly"
        | "stripContext" | "asNumber" => ("value", 0),
        "withLoc" => ("value", 2),
        "soft" | "hard" | "cubic" | "diode" | "asym" | "fold" | "sinefold" | "chebyshev" => {
            ("value", 1)
        }
        "partials" | "phases" => ("", 1),
        "FX" => ("", 0),
        "worklet" => ("", 1),
        "xfade" => ("", 2),
        "filterHaps" | "soundfont" => ("", 1),
        "filterValues" | "withQuerySpan" => ("value", 1),
        "modulate" => ("value", 3),
        "lfo" | "env" | "bmod" | "vst" | "vsti" | "talkit" | "speak" => ("value", 2),
        _ => ("value", 0),
    };
    function
        .set_name(function_name)
        .map_err(|error| error.to_string())?;
    function
        .set_length(length)
        .map_err(|error| error.to_string())?;
    function.set_constructor(true);
    let constructor_prototype =
        rquickjs::Object::new(function.ctx().clone()).map_err(|error| error.to_string())?;
    constructor_prototype
        .prop(
            "constructor",
            rquickjs::object::Property::from(function.clone())
                .writable()
                .configurable(),
        )
        .map_err(|error| error.to_string())?;
    function
        .as_inner()
        .prop(
            "prototype",
            rquickjs::object::Property::from(constructor_prototype).writable(),
        )
        .map_err(|error| error.to_string())?;
    proto
        .prop(
            name,
            rquickjs::object::Property::from(function)
                .writable()
                .configurable(),
        )
        .map_err(|error| error.to_string())
}

fn set_function_length(function: &Function<'_>, length: usize) -> Result<(), String> {
    function
        .set_length(length)
        .map_err(|error| error.to_string())
}

pub(super) fn install<'js>(
    ctx: &Ctx<'js>,
    proto: &rquickjs::Object<'js>,
    globals: &rquickjs::Object<'js>,
) -> Result<(), String> {
    let value_to_midi_function =
        Function::new(ctx.clone(), value_to_midi).map_err(|error| error.to_string())?;
    set_function_length(&value_to_midi_function, 1)?;
    globals
        .set("valueToMidi", value_to_midi_function)
        .map_err(|error| error.to_string())?;
    globals
        .set("useRNG", Function::new(ctx.clone(), use_rng))
        .map_err(|error| error.to_string())?;
    globals
        .set(
            "setDefaultJoin",
            Function::new(ctx.clone(), set_default_join),
        )
        .map_err(|error| error.to_string())?;
    globals
        .set(
            "getControlName",
            Function::new(ctx.clone(), get_control_name),
        )
        .map_err(|error| error.to_string())?;
    globals
        .set("freqToMidi", Function::new(ctx.clone(), freq_to_midi))
        .map_err(|error| error.to_string())?;
    globals
        .set("midiToFreq", Function::new(ctx.clone(), midi_to_freq))
        .map_err(|error| error.to_string())?;
    globals
        .set("getFreq", Function::new(ctx.clone(), get_freq))
        .map_err(|error| error.to_string())?;
    globals
        .set("isNote", Function::new(ctx.clone(), is_note))
        .map_err(|error| error.to_string())?;
    globals
        .set(
            "isNoteWithOctave",
            Function::new(ctx.clone(), is_note_with_octave),
        )
        .map_err(|error| error.to_string())?;
    globals
        .set("midi2note", Function::new(ctx.clone(), midi_to_note))
        .map_err(|error| error.to_string())?;
    globals
        .set("tokenizeNote", Function::new(ctx.clone(), tokenize_note))
        .map_err(|error| error.to_string())?;
    globals
        .set("id", Function::new(ctx.clone(), identity))
        .map_err(|error| error.to_string())?;
    let set_max_polyphony =
        Function::new(ctx.clone(), set_max_polyphony).map_err(|error| error.to_string())?;
    set_function_length(&set_max_polyphony, 1)?;
    globals
        .set("setMaxPolyphony", set_max_polyphony)
        .map_err(|error| error.to_string())?;
    let set_gain_curve =
        Function::new(ctx.clone(), set_gain_curve).map_err(|error| error.to_string())?;
    set_function_length(&set_gain_curve, 1)?;
    globals
        .set("setGainCurve", set_gain_curve)
        .map_err(|error| error.to_string())?;
    globals
        .set("parray", Function::new(ctx.clone(), parray))
        .map_err(|error| error.to_string())?;
    let xfade = Function::new(ctx.clone(), xfade_free).map_err(|error| error.to_string())?;
    set_function_length(&xfade, 3)?;
    globals
        .set("xfade", xfade)
        .map_err(|error| error.to_string())?;
    let morph = Function::new(ctx.clone(), morph).map_err(|error| error.to_string())?;
    set_function_length(&morph, 3)?;
    globals
        .set("morph", morph)
        .map_err(|error| error.to_string())?;
    globals
        .set("seqPLoop", Function::new(ctx.clone(), seq_p_loop))
        .map_err(|error| error.to_string())?;
    let draw_line = Function::new(ctx.clone(), draw_line).map_err(|error| error.to_string())?;
    set_function_length(&draw_line, 1)?;
    globals
        .set("drawLine", draw_line)
        .map_err(|error| error.to_string())?;
    define_method(
        proto,
        "drawLine",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>,
             this: rquickjs::function::This<rquickjs::Value<'js>>,
             args: rquickjs::function::Rest<rquickjs::Value<'js>>| {
                let mut full = Vec::with_capacity(args.0.len() + 1);
                full.push(this.0);
                full.extend(args.0);
                callbacks::draw_line(ctx, rquickjs::function::Rest(full))
            },
        )
        .map_err(|error| error.to_string())?,
    )?;

    let console: rquickjs::Value = globals.get("console").map_err(|error| error.to_string())?;
    if console.is_null() || console.is_undefined() {
        let console = rquickjs::Object::new(ctx.clone()).map_err(|error| error.to_string())?;
        console
            .set(
                "log",
                Function::new(ctx.clone(), |ctx, args| console_call(ctx, args, None)),
            )
            .map_err(|error| error.to_string())?;
        console
            .set(
                "warn",
                Function::new(ctx.clone(), |ctx, args| {
                    console_call(ctx, args, Some("warn"))
                }),
            )
            .map_err(|error| error.to_string())?;
        console
            .set(
                "error",
                Function::new(ctx.clone(), |ctx, args| {
                    console_call(ctx, args, Some("error"))
                }),
            )
            .map_err(|error| error.to_string())?;
        globals
            .set("console", console)
            .map_err(|error| error.to_string())?;
    }

    let register_synth: rquickjs::Value = globals
        .get("registerSynthSounds")
        .map_err(|error| error.to_string())?;
    if register_synth.is_undefined() {
        globals
            .set(
                "registerSynthSounds",
                Function::new(
                    ctx.clone(),
                    |_args: rquickjs::function::Rest<rquickjs::Value<'_>>| {},
                ),
            )
            .map_err(|error| error.to_string())?;
    }
    let arrange_fn = Function::new(ctx.clone(), arrange).map_err(|error| error.to_string())?;
    globals
        .set("arrange", arrange_fn.clone())
        .map_err(|error| error.to_string())?;
    record_builtin_global(
        ctx,
        "arrange",
        arrange_fn.into_value(),
        BuiltinGlobal::Arrange,
    )
    .map_err(|error| error.to_string())?;

    let choose_with_outer = Function::new(ctx.clone(), |ctx, args| {
        choose_with(ctx, args, rustel_core::JoinMode::Outer)
    })
    .map_err(|error| error.to_string())?;
    let choose_with_inner = Function::new(ctx.clone(), |ctx, args| {
        choose_with(ctx, args, rustel_core::JoinMode::Inner)
    })
    .map_err(|error| error.to_string())?;
    set_function_length(&choose_with_outer, 2)?;
    set_function_length(&choose_with_inner, 2)?;
    let choose = Function::new(ctx.clone(), |ctx, args| choose_random(ctx, args, false))
        .map_err(|error| error.to_string())?;
    let choose_in =
        Function::new(ctx.clone(), choose_inner_random).map_err(|error| error.to_string())?;
    let choose_cycles = Function::new(ctx.clone(), |ctx, args| choose_random(ctx, args, true))
        .map_err(|error| error.to_string())?;
    globals
        .set("chooseWith", choose_with_outer)
        .map_err(|error| error.to_string())?;
    globals
        .set("chooseInWith", choose_with_inner)
        .map_err(|error| error.to_string())?;
    for name in ["choose", "chooseOut"] {
        globals
            .set(name, choose.clone())
            .map_err(|error| error.to_string())?;
        record_builtin_global(
            ctx,
            name,
            choose.clone().into_value(),
            BuiltinGlobal::Choose {
                cycles: false,
                inner: false,
            },
        )
        .map_err(|error| error.to_string())?;
    }
    globals
        .set("chooseIn", choose_in.clone())
        .map_err(|error| error.to_string())?;
    record_builtin_global(
        ctx,
        "chooseIn",
        choose_in.into_value(),
        BuiltinGlobal::Choose {
            cycles: false,
            inner: true,
        },
    )
    .map_err(|error| error.to_string())?;
    for name in ["chooseCycles", "randcat"] {
        globals
            .set(name, choose_cycles.clone())
            .map_err(|error| error.to_string())?;
        record_builtin_global(
            ctx,
            name,
            choose_cycles.clone().into_value(),
            BuiltinGlobal::Choose {
                cycles: true,
                inner: true,
            },
        )
        .map_err(|error| error.to_string())?;
    }

    for name in ["cyclesPer", "per", "perCycle", "perx"] {
        let wrapper = new_wrapper(ctx, NativePatternWrapper::plain(span_signal(name)))
            .map_err(|error| error.to_string())?;
        globals
            .set(name, wrapper)
            .map_err(|error| error.to_string())?;
    }

    let hush_method = Function::new(ctx.clone(), hush).map_err(|error| error.to_string())?;
    define_method(proto, "hush", hush_method.clone())?;
    record_builtin_method(ctx, "hush", hush_method.into_value(), BuiltinMethod::Hush)
        .map_err(|error| error.to_string())?;
    define_method(
        proto,
        "splitQueries",
        Function::new(ctx.clone(), split_queries).map_err(|error| error.to_string())?,
    )?;
    define_method(
        proto,
        "innerBind",
        Function::new(ctx.clone(), inner_bind).map_err(|error| error.to_string())?,
    )?;
    define_method(
        proto,
        "outerBind",
        Function::new(ctx.clone(), outer_bind).map_err(|error| error.to_string())?,
    )?;
    define_method(
        proto,
        "bind",
        Function::new(ctx.clone(), mix_bind).map_err(|error| error.to_string())?,
    )?;
    define_method(
        proto,
        "squeezeBind",
        Function::new(ctx.clone(), squeeze_bind).map_err(|error| error.to_string())?,
    )?;
    define_method(
        proto,
        "appLeft",
        Function::new(ctx.clone(), app_left).map_err(|error| error.to_string())?,
    )?;
    define_method(
        proto,
        "appRight",
        Function::new(ctx.clone(), app_right).map_err(|error| error.to_string())?,
    )?;
    define_method(
        proto,
        "appBoth",
        Function::new(ctx.clone(), app_both).map_err(|error| error.to_string())?,
    )?;
    define_method(
        proto,
        "discreteOnly",
        Function::new(ctx.clone(), discrete_only).map_err(|error| error.to_string())?,
    )?;
    define_method(
        proto,
        "onsetsOnly",
        Function::new(ctx.clone(), onsets_only).map_err(|error| error.to_string())?,
    )?;
    define_method(
        proto,
        "stripContext",
        Function::new(ctx.clone(), strip_context).map_err(|error| error.to_string())?,
    )?;
    define_method(
        proto,
        "asNumber",
        Function::new(ctx.clone(), as_number).map_err(|error| error.to_string())?,
    )?;
    define_method(
        proto,
        "withLoc",
        Function::new(ctx.clone(), with_loc).map_err(|error| error.to_string())?,
    )?;
    define_method(
        proto,
        "modulate",
        Function::new(ctx.clone(), modulate).map_err(|error| error.to_string())?,
    )?;
    for kind in ["lfo", "env", "bmod"] {
        define_method(
            proto,
            kind,
            Function::new(ctx.clone(), move |ctx, this, args| {
                modulator_method(ctx, this, args, kind)
            })
            .map_err(|error| error.to_string())?,
        )?;
        let free = Function::new(ctx.clone(), move |ctx, args| {
            modulator_free(ctx, args, kind)
        })
        .map_err(|error| error.to_string())?;
        set_function_length(&free, 1)?;
        globals.set(kind, free).map_err(|error| error.to_string())?;
    }
    for call in ["vst", "vsti"] {
        define_method(
            proto,
            call,
            Function::new(ctx.clone(), move |ctx, this, args| {
                plugin::plugin_method(ctx, this, args, call)
            })
            .map_err(|error| error.to_string())?,
        )?;
        let free = Function::new(ctx.clone(), move |ctx, args| {
            plugin::plugin_free(ctx, args, call)
        })
        .map_err(|error| error.to_string())?;
        set_function_length(&free, 2)?;
        globals.set(call, free).map_err(|error| error.to_string())?;
    }
    define_method(
        proto,
        "talkit",
        Function::new(ctx.clone(), speech::speech_method).map_err(|error| error.to_string())?,
    )?;
    let talkit =
        Function::new(ctx.clone(), speech::speech_free).map_err(|error| error.to_string())?;
    set_function_length(&talkit, 2)?;
    globals
        .set("talkit", talkit)
        .map_err(|error| error.to_string())?;
    define_method(
        proto,
        "speak",
        Function::new(ctx.clone(), speech::speak_method).map_err(|error| error.to_string())?,
    )?;
    let speak =
        Function::new(ctx.clone(), speech::speak_free).map_err(|error| error.to_string())?;
    set_function_length(&speak, 3)?;
    globals
        .set("speak", speak)
        .map_err(|error| error.to_string())?;
    define_method(
        proto,
        "piano",
        Function::new(ctx.clone(), piano).map_err(|error| error.to_string())?,
    )?;
    define_method(
        proto,
        "choose",
        Function::new(ctx.clone(), |ctx, this, args| {
            choose_method(ctx, this, args, false)
        })
        .map_err(|error| error.to_string())?,
    )?;
    define_method(
        proto,
        "choose2",
        Function::new(ctx.clone(), |ctx, this, args| {
            choose_method(ctx, this, args, true)
        })
        .map_err(|error| error.to_string())?,
    )?;

    for algorithm in DISTORTIONS {
        define_method(
            proto,
            algorithm,
            Function::new(ctx.clone(), move |ctx, this, args| {
                distort_method(ctx, this, args, algorithm)
            })
            .map_err(|error| error.to_string())?,
        )?;
        let slot: rquickjs::Value = proto.get(algorithm).map_err(|error| error.to_string())?;
        record_builtin_method(ctx, algorithm, slot, BuiltinMethod::Distort(algorithm))
            .map_err(|error| error.to_string())?;
        let free = Function::new(ctx.clone(), move |ctx, args| {
            distort_free(ctx, args, algorithm)
        })
        .map_err(|error| error.to_string())?;
        set_function_length(&free, 1)?;
        globals
            .set(algorithm, free)
            .map_err(|error| error.to_string())?;
    }

    for name in ["partials", "phases"] {
        define_method(
            proto,
            name,
            Function::new(ctx.clone(), move |ctx, this, args| {
                list_control_method(ctx, this, args, name)
            })
            .map_err(|error| error.to_string())?,
        )?;
        let free = Function::new(ctx.clone(), move |ctx, args| {
            list_control_free(ctx, args, name)
        })
        .map_err(|error| error.to_string())?;
        set_function_length(&free, 1)?;
        globals.set(name, free).map_err(|error| error.to_string())?;
    }
    define_method(
        proto,
        "worklet",
        Function::new(ctx.clone(), super::super::worklet::method)
            .map_err(|error| error.to_string())?,
    )?;
    let worklet = Function::new(ctx.clone(), super::super::worklet::free)
        .map_err(|error| error.to_string())?;
    set_function_length(&worklet, 1)?;
    globals
        .set("worklet", worklet)
        .map_err(|error| error.to_string())?;
    define_method(
        proto,
        "FX",
        Function::new(ctx.clone(), fx).map_err(|error| error.to_string())?,
    )?;
    define_method(
        proto,
        "xfade",
        Function::new(ctx.clone(), xfade_method).map_err(|error| error.to_string())?,
    )?;
    define_method(
        proto,
        "filterHaps",
        Function::new(ctx.clone(), |ctx, this, args| {
            filter_callback(ctx, this, args, true)
        })
        .map_err(|error| error.to_string())?,
    )?;
    define_method(
        proto,
        "filterValues",
        Function::new(ctx.clone(), |ctx, this, args| {
            filter_callback(ctx, this, args, false)
        })
        .map_err(|error| error.to_string())?,
    )?;
    define_method(
        proto,
        "withQuerySpan",
        Function::new(ctx.clone(), with_query_span).map_err(|error| error.to_string())?,
    )?;
    define_method(
        proto,
        "sortHapsByPart",
        Function::new(ctx.clone(), sort_haps_by_part).map_err(|error| error.to_string())?,
    )?;
    define_method(
        proto,
        "soundfont",
        Function::new(ctx.clone(), soundfont_method).map_err(|error| error.to_string())?,
    )?;

    // Preserve existing functions, including the `osc`, `tune` and `midi`
    // registry combinators.
    let passthroughs = std::iter::once(OUTPUT_PASSTHROUGHS.name)
        .chain(OUTPUT_PASSTHROUGHS.synonyms.iter().copied());
    for name in ["osc", "tune", "midi"].into_iter().chain(passthroughs) {
        let current: rquickjs::Value = proto.get(name).map_err(|error| error.to_string())?;
        if current.is_function() {
            continue;
        }
        define_method(
            proto,
            name,
            Function::new(ctx.clone(), identity_method).map_err(|error| error.to_string())?,
        )?;
    }

    Ok(())
}

/// `.soundfont(sf, n = 0)`: selects a custom `.sf2` preset returned by
/// `await loadSoundfont(url)` by setting `s` to the installed soundfont id and
/// `n` to the preset index (which may be a pattern).
fn soundfont_method<'js>(
    ctx: Ctx<'js>,
    this: rquickjs::function::This<rquickjs::Class<'js, NativePatternWrapper<'js>>>,
    args: rquickjs::function::Rest<rquickjs::Value<'js>>,
) -> NativeResult<'js> {
    let (receiver, mut sidecars) = {
        let wrapper = this.0.borrow();
        (wrapper.pattern.clone(), vec![Sidecar::of(&wrapper)])
    };
    let Some(sf) = args.0.first().and_then(rquickjs::Value::as_object) else {
        return derive_wrapper(ctx, receiver, &sidecars);
    };
    let sf_id = sf
        .get::<_, rquickjs::Value>("__rustelSoundfontId")
        .ok()
        .and_then(|v| v.as_string().and_then(|s| s.to_string().ok()))
        .unwrap_or_default();
    if sf_id.is_empty() {
        return derive_wrapper(ctx, receiver, &sidecars);
    }
    use rustel_core::ops::PatOps as _;
    let controls = rustel_core::controls::default_control_registry();
    let s_ctrl = controls.get("s").expect("built-in s control");
    let n_ctrl = controls.get("n").expect("built-in n control");
    let alignment = rustel_core::compose::default_alignment();
    let s_pat = rustel_core::pure(Value::Str(sf_id.into())).map_control(s_ctrl, false);
    let with_s = rustel_core::compose::compose(
        &receiver,
        &s_pat,
        rustel_core::compose::ComposeOp::Set,
        alignment,
    );
    let n_pat = match args.0.get(1) {
        Some(value) if !value.is_undefined() && !value.is_null() => {
            let (pat, sidecar) = reify_bridged(&ctx, value)?;
            sidecars.push(sidecar);
            pat
        }
        _ => rustel_core::pure(Value::F64(0.0)),
    }
    .map_control(n_ctrl, false);
    let with_n = rustel_core::compose::compose(
        &with_s,
        &n_pat,
        rustel_core::compose::ComposeOp::Set,
        alignment,
    );
    derive_wrapper(ctx, with_n, &sidecars)
}

/// Global slot for `setGainCurve(fn)`, retained across score evaluations until
/// another call replaces it.
pub const GAIN_CURVE: &str = "__rustel_gain_curve";

/// Store the gain curve used by the value transform installed after lane
/// composition. The transform shapes gain and any explicit velocity.
fn set_gain_curve<'js>(
    ctx: Ctx<'js>,
    args: rquickjs::function::Rest<rquickjs::Value<'js>>,
) -> rquickjs::Result<()> {
    let curve = args
        .0
        .first()
        .cloned()
        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
    ctx.globals().set(GAIN_CURVE, curve)
}

/// Native polyphony is a runtime setting, so a rejected score cannot change
/// the voice budget of the last good graph and independent sessions stay isolated.
fn set_max_polyphony<'js>(
    ctx: Ctx<'js>,
    args: rquickjs::function::Rest<rquickjs::Value<'js>>,
) -> rquickjs::Result<()> {
    let value = args.0.first().and_then(rquickjs::Value::as_number);
    let maximum = rustel_core::settings::MAX_CONFIGURABLE_POLYPHONY;
    let Some(value) = value.filter(|value| {
        value.is_finite() && value.fract() == 0.0 && *value >= 1.0 && *value <= maximum as f64
    }) else {
        return Err(rquickjs::Exception::throw_range(
            &ctx,
            &format!("setMaxPolyphony requires a whole number from 1 to {maximum}"),
        ));
    };
    rustel_core::settings::set_max_polyphony(value as usize);
    Ok(())
}
