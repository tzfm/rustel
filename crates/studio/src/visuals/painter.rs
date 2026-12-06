//! Painter reference entries and terminal-specific rendering annotations.
// ---------------------------------------------------------------------------
// The painters' reference entries.
//
// The documentation lives beside the renderer that owns it: upstream's words
// where the painter mirrors strudel.cc (Documentation text from the Strudel
// project (AGPL-3.0-or-later), https://strudel.cc). The terminal's own
// divergences live in PAINTER_TERMINAL beside these entries, because they
// describe only the terminal's rendering, not the painter's contract.
// ---------------------------------------------------------------------------

use rustel_core::reference::{ReferenceEntry, ReferenceParam};

/// What this engine's terminal does with a painter and with each of its
/// options, where that differs from the documentation.
///
/// These notes describe only the terminal's own rendering, so they live apart
/// from the presentation-neutral [`ReferenceEntry`]: a painter's reference
/// entry carries no terminal field, and only the studio's reference renderer
/// reads this table. An option the terminal honours exactly as documented is
/// simply absent.
pub(crate) struct PainterTerminal {
    /// The painter's plain name, as the reference entry spells it.
    pub painter: &'static str,
    /// How the terminal draws the painter as a whole.
    pub entry: &'static str,
    /// `(option, note)` pairs for the options that behave differently here.
    pub options: &'static [(&'static str, &'static str)],
    /// The options the terminal reads as numbers where the documentation
    /// gives another default or no bounds.
    pub numbers: &'static [TerminalNumber],
}

/// A number option as the terminal reads it: the value it takes when the
/// score leaves the option out, and the bounds it holds the value to. A
/// switch is 0 or 1.
pub(crate) struct TerminalNumber {
    pub option: &'static str,
    pub default: f64,
    pub min: f64,
    pub max: f64,
}

const fn number(option: &'static str, default: f64, min: f64, max: f64) -> TerminalNumber {
    TerminalNumber {
        option,
        default,
        min,
        max,
    }
}

/// Terminal behaviour of every painter that differs from the documentation.
pub(crate) const PAINTER_TERMINAL: &[PainterTerminal] = &[
    PainterTerminal {
        painter: "pianoroll",
        entry: "In the terminal every option below is honoured except the ones marked. A silent note is a thin stroke through its lane and the sounding one fills it, with a gap after each hit; a plain pianoroll() paints on the stage behind the score, _pianoroll() in rows under its own line. Without fold the pitch range follows the notes on screen unless minMidi, maxMidi or autorange pins it: eight rows cannot spread 10..90. A note's gain fades its bar, as the browser's alpha does. A single lane uses left/right half-blocks for finer timing on basic terminals; hits too dense for a gap use thin ASCII ticks. Several hits can still share a cell.",
        options: &[
            (
                "labels",
                "the pattern's own label() wins, and activeLabel while it sounds",
            ),
            (
                "overscan",
                "ignored: the window is the one option pair, cycles and playhead",
            ),
            (
                "hideNegative",
                "ignored: the roll starts at the score's first cycle",
            ),
            ("smear", "ignored: a cell grid keeps no previous frame"),
            (
                "fill",
                "ignored: a filled cell has no outline to leave instead",
            ),
            (
                "fillActive",
                "ignored: filled and stroked are the same cell here",
            ),
            (
                "stroke",
                "ignored: a filled cell has no outline to leave instead",
            ),
            (
                "strokeActive",
                "ignored: filled and stroked are the same cell here",
            ),
            (
                "fontFamily",
                "ignored: the terminal's font is the terminal's",
            ),
        ],
        // Folded unless told not to: eight rows cannot spread 10..90. And
        // the range follows the notes until it is pinned.
        numbers: &[
            number("fold", 1.0, 0.0, 1.0),
            number("autorange", 1.0, 0.0, 1.0),
        ],
    },
    PainterTerminal {
        painter: "punchcard",
        entry: "The same painter as pianoroll here, fed by the highlighter: a plain punchcard() shows every event the highlighter sees, the whole stack, while _punchcard() is tagged to its own pattern. Every pianoroll option applies, with the same exceptions.",
        options: &[],
        numbers: &[],
    },
    PainterTerminal {
        painter: "wordfall",
        entry: "A punchcard on its side with labels on: time falls from the top, one lane per value across. Every pianoroll option applies, with the same exceptions.",
        options: &[],
        numbers: &[],
    },
    PainterTerminal {
        painter: "spiral",
        entry: "In the terminal the spiral is drawn in Braille, with a dotted guide track and a legend naming what sounds now. The units are the same everywhere: stretch is turns per cycle, inset is cycles from the centre to the playhead, steady is how much of the clock's turn the track follows.",
        options: &[
            (
                "size",
                "ignored: the spiral fills the rows its call is given",
            ),
            (
                "thickness",
                "ignored: an arc is as thick as the dots it is drawn with",
            ),
            ("cap", "ignored: dots have no end caps"),
            (
                "playheadLength",
                "ignored: the playhead is a tick across the track, which at this size a dash could not be",
            ),
            ("playheadThickness", "ignored: see playheadLength"),
            ("logSpiral", "ignored, as on strudel.cc"),
        ],
        numbers: &[
            number("stretch", 1.0, 0.1, 4.0),
            number("inset", 3.0, 0.5, 12.0),
            number("steady", 1.0, -4.0, 4.0),
            number("padding", 0.0, 0.0, 1.0),
        ],
    },
    PainterTerminal {
        painter: "pitchwheel",
        entry: "In the terminal the wheel sits at the left of its rows with the note names beside it, drawn in Braille. An edoScale'd event sets edo and root itself, and the divisions outside its scale are drawn faint.",
        options: &[
            ("root", "a frequency in Hz - a note name is taken too"),
            (
                "thickness",
                "ignored: a pixel width has no meaning on a cell grid",
            ),
            ("hapRadius", "ignored: a note is a two-dot disc"),
            (
                "mode",
                "flake draws a hand to each note, polygon joins them",
            ),
            ("margin", "ignored: the wheel is fitted to its rows"),
        ],
        numbers: &[],
    },
    PainterTerminal {
        painter: "scope",
        entry: "scope and tscope are one widget here: the trace is aligned unless align: 0. It fills its pane instead of a fixed quarter-pane scale, which in a six-row widget would be two rows tall.",
        options: &[
            ("color", "the pattern's own color() wins over it"),
            ("thickness", "ignored: the trace is one Braille dot thick"),
            (
                "trigger",
                "the level the trace starts at, not a switch - align is the switch",
            ),
        ],
        // A scope that names no scale is fitted to its pane at a scale of
        // 1. Naming one, even 1, ends the fit.
        numbers: &[
            number("scale", 1.0, 0.01, 8.0),
            number("pos", 0.5, 0.0, 1.0),
            number("trigger", 0.0, -1.0, 1.0),
        ],
    },
    PainterTerminal {
        painter: "fscope",
        entry: "Frequency-domain oscilloscope drawn as vertical half-block bars across FFT bins anchored at `pos` with symmetry set by `lean` (`0.5` symmetric, `1` upward, `0` downward). Uses the live analyser spectrum in six rows inline (`_fscope`) or full-pane behind the editor (`fscope`).",
        options: &[("color", "the pattern's own color() wins over it")],
        numbers: &[
            number("scale", 1.0, 0.01, 4.0),
            number("pos", 0.5, 0.0, 1.0),
            number("lean", 0.5, 0.0, 1.0),
            number("min", -100.0, -180.0, -1.0),
            number("max", 0.0, -99.0, 24.0),
        ],
    },
    PainterTerminal {
        painter: "spectrum",
        entry: "In the terminal this is an analyser by default, not a scrolling spectrogram: log-spaced bars across the width of the pane, low frequencies at the left, each bar the loudest band in its slice, rising at once and falling smoothly, with a peak mark that holds a moment and 100/1k/10k marks underneath when the pane is five rows or taller. scroll: 1 draws the spectrogram instead - time across with the newest frame at the right edge, frequency up the rows, level as colour over the ground - on half blocks on either glyph tier, and on real pixels where the terminal has them.",
        options: &[
            ("thickness", "ignored, as on strudel.cc"),
            ("speed", "columns a frame, with scroll: 1"),
            ("scroll", "only here"),
            ("color", "only here"),
        ],
        numbers: &[
            number("min", -80.0, -120.0, 0.0),
            number("max", 0.0, -120.0, 0.0),
        ],
    },
    PainterTerminal {
        painter: "video",
        entry: "Small by default: eight rows under its own line, a real picture on a kitty terminal and coloured cells on the glyph tiers, the clip's shape kept inside the rows. A plain video() paints the stage behind the score. The frame is the one the clock says is showing; between the clip's kept frames the earlier one shows, and past the last one the last one holds.",
        options: &[],
        numbers: &[],
    },
    PainterTerminal {
        painter: "print",
        entry: "print() writes to the log. _print() shows the events in six rows under its own line, the newest last, and writes nothing to the log.",
        options: &[],
        numbers: &[],
    },
    PainterTerminal {
        painter: "markcss",
        entry: "Accepted and never drawn: the studio highlights sounding events in its own theme's colours, which a CSS rule cannot describe.",
        options: &[],
        numbers: &[],
    },
];

/// The terminal's note for a painter as a whole; empty when the terminal does
/// exactly what the documentation says.
pub(crate) fn painter_terminal_entry(painter: &str) -> &'static str {
    let painter = painter.strip_prefix('_').unwrap_or(painter);
    PAINTER_TERMINAL
        .iter()
        .find(|painter_terminal| painter_terminal.painter == painter)
        .map(|painter_terminal| painter_terminal.entry)
        .unwrap_or("")
}

/// The terminal's note for one of a painter's options; empty when the option
/// is honoured exactly as documented.
pub(crate) fn painter_terminal_option(painter: &str, option: &str) -> &'static str {
    let painter = painter.strip_prefix('_').unwrap_or(painter);
    PAINTER_TERMINAL
        .iter()
        .find(|painter_terminal| painter_terminal.painter == painter)
        .and_then(|painter_terminal| {
            painter_terminal
                .options
                .iter()
                .find(|(name, _)| *name == option)
                .map(|(_, note)| *note)
        })
        .unwrap_or("")
}

/// How the terminal reads one of a painter's options as a number, when it
/// differs from the documentation.
pub(crate) fn painter_terminal_number(
    painter: &str,
    option: &str,
) -> Option<&'static TerminalNumber> {
    let painter = painter.strip_prefix('_').unwrap_or(painter);
    PAINTER_TERMINAL
        .iter()
        .find(|painter_terminal| painter_terminal.painter == painter)?
        .numbers
        .iter()
        .find(|number| number.option.eq_ignore_ascii_case(option))
}

/// The painters' entries, in the order the renderer dispatches them.
pub(crate) const REFERENCE_ENTRIES: &[ReferenceEntry] = &[
    ReferenceEntry {
        name: "_print",
        synonyms: &[],
        summary: "Shows the time and the values of each event under the call.",
        description: "Shows each event that has sounded, with its time in cycles and its values. `print` writes the same text to the log.",
        params: &[
            ReferenceParam {
                name: "options",
                r#type: "Object",
                description: "an object with the keys below, as { round: 2 }",
            },
            ReferenceParam {
                name: "options.round",
                r#type: "number",
                description: "decimal digits for the event time. defaults to 4. `0` shows only the cycle",
            },
            ReferenceParam {
                name: "options.padding",
                r#type: "number",
                description: "integer digits reserved for the cycle. defaults to 3",
            },
        ],
        examples: &[
            "s(\"bd sd hh cp\")._print()",
            "s(\"bd sd hh cp\")._print({ round: 1, padding: 5 })",
        ],
        tags: &["visualization"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    ReferenceEntry {
        name: "pianoroll",
        synonyms: &[],
        summary: "Visualises a pattern as a scrolling 'pianoroll', displayed in the background of the editor.",
        description: "Visualises a pattern as a scrolling 'pianoroll', displayed in the background of the editor. To show a pianoroll for all running patterns, use `all(pianoroll)`. To have a pianoroll appear below\na pattern instead, prefix with `_`, e.g.: `sound(\"bd sd\")._pianoroll()`.",
        params: &[
            ReferenceParam {
                name: "options",
                r#type: "Object",
                description: "Object containing all the optional following parameters as key value pairs:",
            },
            ReferenceParam {
                name: "cycles",
                r#type: "integer",
                description: "number of cycles to be displayed at the same time - defaults to 4",
            },
            ReferenceParam {
                name: "playhead",
                r#type: "number",
                description: "location of the active notes on the time axis - 0 to 1, defaults to 0.5",
            },
            ReferenceParam {
                name: "vertical",
                r#type: "boolean",
                description: "displays the roll vertically - 0 by default",
            },
            ReferenceParam {
                name: "labels",
                r#type: "boolean",
                description: "displays labels on individual notes (see the label function) - 0 by default",
            },
            ReferenceParam {
                name: "flipTime",
                r#type: "boolean",
                description: "reverse the direction of the roll - 0 by default",
            },
            ReferenceParam {
                name: "flipValues",
                r#type: "boolean",
                description: "reverse the relative location of notes on the value axis - 0 by default",
            },
            ReferenceParam {
                name: "overscan",
                r#type: "number",
                description: "lookup X cycles outside of the cycles window to display notes in advance - 1 by default",
            },
            ReferenceParam {
                name: "hideNegative",
                r#type: "boolean",
                description: "hide notes with negative time (before starting playing the pattern) - 0 by default",
            },
            ReferenceParam {
                name: "smear",
                r#type: "boolean",
                description: "notes leave a solid trace - 0 by default",
            },
            ReferenceParam {
                name: "fold",
                r#type: "boolean",
                description: "notes takes the full value axis width - 0 by default",
            },
            ReferenceParam {
                name: "active",
                r#type: "string",
                description: "hexadecimal or CSS color of the active notes - defaults to #FFCA28",
            },
            ReferenceParam {
                name: "inactive",
                r#type: "string",
                description: "hexadecimal or CSS color of the inactive notes - defaults to #7491D2",
            },
            ReferenceParam {
                name: "background",
                r#type: "string",
                description: "hexadecimal or CSS color of the background - defaults to transparent",
            },
            ReferenceParam {
                name: "playheadColor",
                r#type: "string",
                description: "hexadecimal or CSS color of the line representing the play head - defaults to white",
            },
            ReferenceParam {
                name: "fill",
                r#type: "boolean",
                description: "notes are filled with color (otherwise only the label is displayed) - 0 by default",
            },
            ReferenceParam {
                name: "fillActive",
                r#type: "boolean",
                description: "active notes are filled with color - 0 by default",
            },
            ReferenceParam {
                name: "stroke",
                r#type: "boolean",
                description: "notes are shown with colored borders - 0 by default",
            },
            ReferenceParam {
                name: "strokeActive",
                r#type: "boolean",
                description: "active notes are shown with colored borders - 0 by default",
            },
            ReferenceParam {
                name: "hideInactive",
                r#type: "boolean",
                description: "only active notes are shown - 0 by default",
            },
            ReferenceParam {
                name: "colorizeInactive",
                r#type: "boolean",
                description: "use note color for inactive notes - 1 by default",
            },
            ReferenceParam {
                name: "fontFamily",
                r#type: "string",
                description: "define the font used by notes labels - defaults to 'monospace'",
            },
            ReferenceParam {
                name: "minMidi",
                r#type: "integer",
                description: "minimum note value to display on the value axis - defaults to 10",
            },
            ReferenceParam {
                name: "maxMidi",
                r#type: "integer",
                description: "maximum note value to display on the value axis - defaults to 90",
            },
            ReferenceParam {
                name: "autorange",
                r#type: "boolean",
                description: "automatically calculate the minMidi and maxMidi parameters - 0 by default",
            },
        ],
        examples: &[
            "note(\"c2 a2 eb2\")\n.euclid(5,8)\n.s('sawtooth')\n.lpenv(4).lpf(300)\n.pianoroll({ labels: 1 })",
        ],
        tags: &["visualization"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    ReferenceEntry {
        name: "punchcard",
        synonyms: &[],
        summary: "A pianoroll fed by the highlighter's events: the whole stack for `punchcard()`, its own pattern for `_punchcard()`.",
        description: "Visualises a pattern as a scrolling 'pianoroll', displayed in the background of the editor. To show a pianoroll for all running patterns, use `all(pianoroll)`. To have a pianoroll appear below\na pattern instead, prefix with `_`, e.g.: `sound(\"bd sd\")._pianoroll()`.\n\nHere and everywhere else this language plays, `pianoroll` and `punchcard` are one renderer fed differently: a plain `punchcard()` shows every event the highlighter sees, the whole stack, while `_punchcard()` is tagged to its own pattern like `_pianoroll()`.",
        params: &[ReferenceParam {
            name: "options",
            r#type: "Object",
            description: "the same options as pianoroll",
        }],
        examples: &[
            "note(\"c a f e\").color(\"white\").punchcard()",
            "note(\"c a f e\").color(\"white\")\n.punchcard()\n.color(\"cyan\")",
        ],
        tags: &["visualization"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    ReferenceEntry {
        name: "wordfall",
        synonyms: &[],
        summary: "Displays a vertical pianoroll with event labels.",
        description: "Displays a vertical pianoroll with event labels.\nSupports all the same options as pianoroll.",
        params: &[],
        examples: &[],
        tags: &["visualization"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    ReferenceEntry {
        name: "spiral",
        synonyms: &[],
        summary: "Displays a spiral visual.",
        description: "Displays a spiral visual.",
        params: &[
            ReferenceParam {
                name: "options",
                r#type: "Object",
                description: "Object containing all the optional following parameters as key value pairs:",
            },
            ReferenceParam {
                name: "stretch",
                r#type: "number",
                description: "controls the rotations per cycle ratio, where 1 = 1 cycle / 360 degrees",
            },
            ReferenceParam {
                name: "size",
                r#type: "number",
                description: "the diameter of the spiral",
            },
            ReferenceParam {
                name: "thickness",
                r#type: "number",
                description: "line thickness",
            },
            ReferenceParam {
                name: "cap",
                r#type: "string",
                description: "style of line ends: butt (default), round, square",
            },
            ReferenceParam {
                name: "inset",
                r#type: "number",
                description: "number of rotations before spiral starts (default 3)",
            },
            ReferenceParam {
                name: "playheadColor",
                r#type: "string",
                description: "color of playhead, defaults to white",
            },
            ReferenceParam {
                name: "playheadLength",
                r#type: "number",
                description: "length of playhead in rotations, defaults to 0.02",
            },
            ReferenceParam {
                name: "playheadThickness",
                r#type: "number",
                description: "thickness of playheadrotations, defaults to thickness",
            },
            ReferenceParam {
                name: "padding",
                r#type: "number",
                description: "space around spiral",
            },
            ReferenceParam {
                name: "steady",
                r#type: "number",
                description: "steadyness of spiral vs playhead. 1 = spiral doesn't move, playhead does.",
            },
            ReferenceParam {
                name: "activeColor",
                r#type: "number",
                description: "color of active segment. defaults to foreground of theme",
            },
            ReferenceParam {
                name: "inactiveColor",
                r#type: "number",
                description: "color of inactive segments. defaults to gutterForeground of theme",
            },
            ReferenceParam {
                name: "colorizeInactive",
                r#type: "boolean",
                description: "wether or not to colorize inactive segments, defaults to 0",
            },
            ReferenceParam {
                name: "fade",
                r#type: "boolean",
                description: "wether or not past and future should fade out. defaults to 1",
            },
            ReferenceParam {
                name: "logSpiral",
                r#type: "boolean",
                description: "wether or not the spiral should be logarithmic. defaults to 0",
            },
        ],
        examples: &[
            "note(\"c2 a2 eb2\")\n.euclid(5,8)\n.s('sawtooth')\n.lpenv(4).lpf(300)\n._spiral({ steady: .96 })",
        ],
        tags: &["visualization"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    ReferenceEntry {
        name: "pitchwheel",
        synonyms: &[],
        summary: "Renders a pitch circle to visualize frequencies within one octave",
        description: "Renders a pitch circle to visualize frequencies within one octave",
        params: &[
            ReferenceParam {
                name: "hapcircles",
                r#type: "number",
                description: "",
            },
            ReferenceParam {
                name: "circle",
                r#type: "number",
                description: "",
            },
            ReferenceParam {
                name: "edo",
                r#type: "number",
                description: "",
            },
            ReferenceParam {
                name: "root",
                r#type: "string",
                description: "",
            },
            ReferenceParam {
                name: "thickness",
                r#type: "number",
                description: "",
            },
            ReferenceParam {
                name: "hapRadius",
                r#type: "number",
                description: "",
            },
            ReferenceParam {
                name: "mode",
                r#type: "string",
                description: "",
            },
            ReferenceParam {
                name: "margin",
                r#type: "number",
                description: "",
            },
        ],
        examples: &[
            "n(\"0 .. 12\").scale(\"C:chromatic\")\n.s(\"sawtooth\")\n.lpf(500)\n._pitchwheel()",
        ],
        tags: &["visualization"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    ReferenceEntry {
        name: "scope",
        synonyms: &["tscope"],
        summary: "Renders an oscilloscope for the time domain of the audio signal.",
        description: "Renders an oscilloscope for the time domain of the audio signal.",
        params: &[
            ReferenceParam {
                name: "config",
                r#type: "object",
                description: "optional config with options:",
            },
            ReferenceParam {
                name: "align",
                r#type: "boolean",
                description: "if 1, the scope will be aligned to the first zero crossing. defaults to 1",
            },
            ReferenceParam {
                name: "color",
                r#type: "string",
                description: "line color as hex or color name. defaults to white.",
            },
            ReferenceParam {
                name: "thickness",
                r#type: "number",
                description: "line thickness. defaults to 3",
            },
            ReferenceParam {
                name: "scale",
                r#type: "number",
                description: "scales the y-axis. Defaults to 0.25",
            },
            ReferenceParam {
                name: "pos",
                r#type: "number",
                description: "y-position relative to screen height. 0 = top, 1 = bottom of screen",
            },
            ReferenceParam {
                name: "trigger",
                r#type: "number",
                description: "amplitude value that is used to align the scope. defaults to 0.",
            },
        ],
        examples: &["s(\"sawtooth\")._scope()"],
        tags: &["visualization"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    ReferenceEntry {
        name: "fscope",
        synonyms: &[],
        summary: "Renders a frequency-domain oscilloscope for the audio signal.",
        description: "Renders a frequency-domain oscilloscope across FFT bins. `pos` places the baseline, `lean` shifts bars above or below the baseline (0.5 centered, 1 upward, 0 downward), `scale` scales bar height, and `min`/`max` set the decibel range.",
        params: &[
            ReferenceParam {
                name: "config",
                r#type: "object",
                description: "optional config with color, scale, pos, lean, min, max",
            },
            ReferenceParam {
                name: "color",
                r#type: "string",
                description: "bar color as hex, hsl(), or color name.",
            },
            ReferenceParam {
                name: "scale",
                r#type: "number",
                description: "scales bar height (default 1 in terminal panes).",
            },
            ReferenceParam {
                name: "pos",
                r#type: "number",
                description: "baseline y-position from 0 (top) to 1 (bottom).",
            },
            ReferenceParam {
                name: "lean",
                r#type: "number",
                description: "vertical alignment around pos (0.5 symmetric, 1 up, 0 down).",
            },
            ReferenceParam {
                name: "min",
                r#type: "number",
                description: "minimum dB floor (default -100).",
            },
            ReferenceParam {
                name: "max",
                r#type: "number",
                description: "maximum dB ceiling (default 0).",
            },
        ],
        examples: &["s(\"sawtooth\")._fscope()", "s(\"sawtooth\").fscope()"],
        tags: &["visualization"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    ReferenceEntry {
        name: "spectrum",
        synonyms: &[],
        summary: "Renders a spectrum analyzer for the incoming audio signal.",
        description: "Renders a spectrum analyzer for the incoming audio signal.",
        params: &[
            ReferenceParam {
                name: "config",
                r#type: "object",
                description: "optional config with options:",
            },
            ReferenceParam {
                name: "thickness",
                r#type: "integer",
                description: "line thickness in px (default 3)",
            },
            ReferenceParam {
                name: "speed",
                r#type: "integer",
                description: "scroll speed (default 1)",
            },
            ReferenceParam {
                name: "min",
                r#type: "integer",
                description: "min db (default -80)",
            },
            ReferenceParam {
                name: "max",
                r#type: "integer",
                description: "max db (default 0)",
            },
            ReferenceParam {
                name: "scroll",
                r#type: "boolean",
                description: "draw a scrolling spectrogram instead of the analyser (default 0)",
            },
            ReferenceParam {
                name: "color",
                r#type: "string",
                description: "the bars' colour; the pattern's own color() wins over it",
            },
        ],
        examples: &[
            "n(\"<0 4 <2 3> 1>*3\")\n.off(1/8, add(n(5)))\n.off(1/5, add(n(7)))\n.scale(\"d3:minor:pentatonic\")\n.s('sine')\n.dec(.3).room(.5)\n._spectrum()",
        ],
        tags: &["visualization"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    ReferenceEntry {
        name: "video",
        synonyms: &[],
        summary: "Shows the picture of a video sample while its sound plays.",
        description: "Shows the picture of a video sample while its sound plays. The frame follows the pattern's clock, so the picture plays with the sample and holds when the transport holds. The picture decodes once per clip and stays small. H.264, HEVC, AV1, VP9, VP8 and Motion JPEG decode in this build. A clip in another video codec says which codec it is.",
        params: &[],
        examples: &["$: s(\"bd\")._video()"],
        tags: &["visualization"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    ReferenceEntry {
        name: "markcss",
        synonyms: &[],
        summary: "Overrides the css of highlighted events.",
        description: "Overrides the css of highlighted events. Make sure to use single quotes!",
        params: &[ReferenceParam {
            name: "css",
            r#type: "string",
            description: "the css to give a sounding event's highlight, in single quotes",
        }],
        examples: &["note(\"c a f e\")\n.markcss('text-decoration:underline')"],
        tags: &["visualization"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
];
