//! Tidal scale degrees count semitones from zero. A rooted scale names pitches.

use std::sync::LazyLock;

use num_traits::ToPrimitive;
use rquickjs::{Ctx, Function};
use rustel_core::{
    Value, combinators, ops::PatOps, register::Registration, tonaljs,
    tonaljs_scales::SCALE_DICTIONARY, util,
};

use super::{
    call_method, derive_wrapper, first_value, is_controls, native_curry, registry, reify_bridged,
    unwrap_pattern,
};

pub(super) fn scale<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<rquickjs::Value<'js>> {
    // Keep the library's join, source spans and step count. Only the body differs.
    static SCALE: LazyLock<Registration> = LazyLock::new(|| Registration {
        func: rustel_core::native_combinator!(|args, degrees| apply(args, degrees)),
        ..registry().get("scale").expect("native scale").clone()
    });
    let raw = Function::new(
        ctx.clone(),
        |ctx: Ctx<'js>, names: rquickjs::Value<'js>, degrees: rquickjs::Value<'js>| {
            if unwrap_pattern(&degrees).is_some()
                && first_value(&degrees)?.is_some_and(|first| is_controls(&first))
            {
                return call_method(&ctx, "scale", degrees, vec![names]);
            }
            let (names, name_sidecar) = reify_bridged(&ctx, &names)?;
            let (degrees, degree_sidecar) = reify_bridged(&ctx, &degrees)?;
            let pattern = SCALE.call(&[names], degrees);
            Ok(derive_wrapper(ctx, pattern, &[name_sidecar, degree_sidecar])?.into_value())
        },
    )?;
    Ok(native_curry(ctx, raw, 2, Vec::new())?.into_value())
}

fn apply<P: PatOps>(args: &[Value], degrees: P) -> P {
    let tones = args.first().and_then(Value::as_str).and_then(|name| {
        SCALES
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, tones)| tones)
    });
    let Some(tones) = tones else {
        // Mini reads a rooted name such as C:minor as a list.
        return combinators::scale_owned(
            degrees,
            args.first().cloned().unwrap_or(Value::Undefined),
        );
    };
    degrees.fmap(move |value| {
        let degree = value
            .as_f64()
            .or_else(|| value.as_str().and_then(util::tidal_note));
        let Some(index) = degree.filter(|n| n.fract() == 0.0).and_then(|n| n.to_i64()) else {
            rustel_core::signal_query_error(|| {
                format!(
                    "tidal: scale expects an integer degree, got {}",
                    value.show()
                )
            });
            return Value::Undefined;
        };
        let len = tones.len() as i64;
        let octave = index.div_euclid(len);
        Value::F64(tones[index.rem_euclid(len) as usize] + 12.0 * octave as f64)
    })
}

pub(super) fn names() -> impl Iterator<Item = &'static str> {
    SCALES.iter().map(|(name, _)| *name)
}

// Resolve common scales once. Only scales with different intervals need their own notes.
fn named(name: &str) -> Vec<f64> {
    let (_, _, intervals) = SCALE_DICTIONARY
        .iter()
        .find(|(key, aliases, _)| name == *key || aliases.contains(&name))
        .unwrap_or_else(|| panic!("missing scale {name}"));
    intervals
        .iter()
        .map(|interval| tonaljs::interval_semitones(interval).expect("scale interval") as f64)
        .collect()
}

static SCALES: LazyLock<[(&str, Vec<f64>); 76]> = LazyLock::new(|| {
    [
        ("minPent", named("minor pentatonic")),
        ("majPent", named("major pentatonic")),
        ("ritusen", named("ritusen")),
        ("egyptian", named("egyptian")),
        ("kumai", named("kumoi")),
        ("hirajoshi", named("hirajoshi")),
        ("iwato", named("iwato")),
        ("chinese", named("chinese")),
        ("indian", named("indian")),
        ("pelog", named("pelog")),
        ("prometheus", vec![0., 2., 4., 6., 11.]),
        ("scriabin", named("scriabin")),
        ("gong", named("major pentatonic")),
        ("shang", named("egyptian")),
        ("jiao", named("malkos raga")),
        ("zhi", named("ritusen")),
        ("yu", named("minor pentatonic")),
        ("whole", named("whole tone")),
        ("wholetone", named("whole tone")),
        ("augmented", named("augmented")),
        ("augmented2", named("six tone symmetric")),
        ("hexMajor7", vec![0., 2., 4., 7., 9., 11.]),
        ("hexDorian", vec![0., 2., 3., 5., 7., 10.]),
        ("hexPhrygian", vec![0., 1., 3., 5., 8., 10.]),
        ("hexSus", named("piongio")),
        ("hexMajor6", vec![0., 2., 4., 5., 7., 9.]),
        ("hexAeolian", vec![0., 3., 5., 7., 8., 10.]),
        ("major", named("major")),
        ("ionian", named("ionian")),
        ("dorian", named("dorian")),
        ("phrygian", named("phrygian")),
        ("lydian", named("lydian")),
        ("mixolydian", named("mixolydian")),
        ("aeolian", named("aeolian")),
        ("minor", named("minor")),
        ("locrian", named("locrian")),
        ("harmonicMinor", named("harmonic minor")),
        ("harmonicMajor", named("harmonic major")),
        ("melodicMinor", named("melodic minor")),
        ("melodicMinorDesc", named("minor")),
        ("melodicMajor", named("hindu")),
        ("bartok", named("hindu")),
        ("hindu", named("hindu")),
        ("todi", named("todi raga")),
        ("purvi", named("double harmonic lydian")),
        ("marva", vec![0., 1., 4., 6., 7., 9., 11.]),
        ("bhairav", named("double harmonic major")),
        ("ahirbhairav", vec![0., 1., 4., 5., 7., 9., 10.]),
        ("superLocrian", named("super locrian")),
        ("romanianMinor", named("romanian minor")),
        ("hungarianMinor", named("hungarian minor")),
        ("neapolitanMinor", named("balinese")),
        ("enigmatic", named("enigmatic")),
        ("spanish", named("spanish")),
        ("leadingWhole", named("leading whole tone")),
        ("lydianMinor", named("lydian minor")),
        ("neapolitanMajor", named("neapolitan major")),
        ("locrianMajor", named("locrian major")),
        ("diminished", named("half-whole diminished")),
        ("octatonic", named("half-whole diminished")),
        ("diminished2", named("diminished")),
        ("octatonic2", named("diminished")),
        ("messiaen1", named("whole tone")),
        ("messiaen2", named("half-whole diminished")),
        ("messiaen3", named("messiaen's mode #3")),
        ("messiaen4", named("messiaen's mode #4")),
        ("messiaen5", named("messiaen's mode #5")),
        ("messiaen6", named("messiaen's mode #6")),
        ("messiaen7", named("messiaen's mode #7")),
        ("chromatic", named("chromatic")),
        ("bayati", vec![0., 1.5, 3., 5., 7., 8., 10.]),
        ("hijaz", vec![0., 1., 4., 5., 7., 8.5, 10.]),
        ("sikah", vec![0., 1.5, 3.5, 5.5, 7., 8.5, 10.5]),
        ("rast", vec![0., 2., 3.5, 5., 7., 9., 10.5]),
        ("saba", vec![0., 1.5, 3., 4., 6., 8., 10.]),
        ("iraq", vec![0., 1.5, 3.5, 5., 6.5, 8.5, 10.5]),
    ]
});
