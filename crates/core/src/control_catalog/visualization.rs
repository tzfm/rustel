use super::{ControlRow, ReferenceEntry, ReferenceParam};

pub(super) const ACTIVE_LABEL: ControlRow = ControlRow {
    names: &["activeLabel"],
    aliases: &[],
    reference:         ReferenceEntry {
        name: "activeLabel",
        synonyms: &[],
        summary: "the label the painter shows while the event sounds",
        description: "label(\"a:b\") spreads onto label and activeLabel positionally. A painter shows the plain label while the event is quiet and this one while it sounds, falling back to the note name or the sound. The audio engine reads neither.",
        params: &[
            ReferenceParam {
                name: "value",
                r#type: "string | Pattern",
                description: "text to show while sounding",
            },
        ],
        examples: &[
            "note(\"c e g\").label(\"quiet:LOUD\")",
        ],
        tags: &["control", "visualization"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
};

pub(super) const LABEL: ControlRow = ControlRow {
    names: &["label", "activeLabel"],
    aliases: &[],
    reference: ReferenceEntry {
        name: "label",
        synonyms: &[],
        summary: "Sets the displayed text for an event on the pianoroll",
        description: "Sets the displayed text for an event on the pianoroll",
        params: &[
            ReferenceParam {
                name: "label",
                r#type: "string",
                description: "text to display",
            },
        ],
        examples: &[],
        tags: &["visualization"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
};

pub(super) const COLOR: ControlRow = ControlRow {
    names: &["color"],
    aliases: &["colour"],
    reference: ReferenceEntry {
        name: "color",
        synonyms: &["colour"],
        summary: "Sets the color of the hap in visualizations like pianoroll or highlighting.",
        description: "Sets the color of the hap in visualizations like pianoroll or highlighting.",
        params: &[
            ReferenceParam {
                name: "color",
                r#type: "string",
                description: "Hexadecimal or CSS color name",
            },
        ],
        examples: &[],
        tags: &["visualization"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
};

const DRAWING_VALUE: &str = "The event keeps the value, and rescale, moveXY and zoomIn change it. No visual of rustel draws it.";

pub(super) const X: ControlRow = ControlRow {
    names: &["x"],
    aliases: &[],
    reference: ReferenceEntry {
        name: "x",
        synonyms: &[],
        summary: "Horizontal position of an event in a drawing",
        description: DRAWING_VALUE,
        params: &[
            ReferenceParam {
                name: "value",
                r#type: "number | Pattern",
                description: "position, where 0 is the left edge and 1 the right one",
            },
        ],
        examples: &[],
        tags: &["visualization"],
        no_autocomplete: true,
        deprecated: false,
        origin: "rustel",
    },
};

pub(super) const Y: ControlRow = ControlRow {
    names: &["y"],
    aliases: &[],
    reference: ReferenceEntry {
        name: "y",
        synonyms: &[],
        summary: "Vertical position of an event in a drawing",
        description: DRAWING_VALUE,
        params: &[
            ReferenceParam {
                name: "value",
                r#type: "number | Pattern",
                description: "position, where 0 is the top edge and 1 the bottom one",
            },
        ],
        examples: &[],
        tags: &["visualization"],
        no_autocomplete: true,
        deprecated: false,
        origin: "rustel",
    },
};

pub(super) const W: ControlRow = ControlRow {
    names: &["w"],
    aliases: &[],
    reference: ReferenceEntry {
        name: "w",
        synonyms: &[],
        summary: "Width of an event in a drawing",
        description: DRAWING_VALUE,
        params: &[
            ReferenceParam {
                name: "value",
                r#type: "number | Pattern",
                description: "width, where 1 is the whole drawing",
            },
        ],
        examples: &[],
        tags: &["visualization"],
        no_autocomplete: true,
        deprecated: false,
        origin: "rustel",
    },
};

pub(super) const H: ControlRow = ControlRow {
    names: &["h"],
    aliases: &[],
    reference: ReferenceEntry {
        name: "h",
        synonyms: &[],
        summary: "Height of an event in a drawing",
        description: DRAWING_VALUE,
        params: &[
            ReferenceParam {
                name: "value",
                r#type: "number | Pattern",
                description: "height, where 1 is the whole drawing",
            },
        ],
        examples: &[],
        tags: &["visualization"],
        no_autocomplete: true,
        deprecated: false,
        origin: "rustel",
    },
};

pub(super) const ANGLE: ControlRow = ControlRow {
    names: &["angle"],
    aliases: &[],
    reference: ReferenceEntry {
        name: "angle",
        synonyms: &[],
        summary: "Direction of an event in a round drawing",
        description: DRAWING_VALUE,
        params: &[
            ReferenceParam {
                name: "value",
                r#type: "number | Pattern",
                description: "direction, where 1 is a full turn",
            },
        ],
        examples: &[],
        tags: &["visualization"],
        no_autocomplete: true,
        deprecated: false,
        origin: "rustel",
    },
};

pub(super) const R: ControlRow = ControlRow {
    names: &["r"],
    aliases: &[],
    reference: ReferenceEntry {
        name: "r",
        synonyms: &[],
        summary: "Distance of an event from the center of a round drawing",
        description: DRAWING_VALUE,
        params: &[
            ReferenceParam {
                name: "value",
                r#type: "number | Pattern",
                description: "distance, where 1 is the edge",
            },
        ],
        examples: &[],
        tags: &["visualization"],
        no_autocomplete: true,
        deprecated: false,
        origin: "rustel",
    },
};
