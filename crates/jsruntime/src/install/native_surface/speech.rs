use super::*;

/// A call with settings, for a refusal to show.
const EXAMPLE: &str = "talkit('hello', { pitch: 120 })";

/// What one argument of a talkit call sets in the speech object of a hap.
enum Field {
    /// The text. It replaces the whole speech object, so a second text on
    /// the same hap speaks in place of the first.
    Text,
    /// A key of the object the score wrote: `pitch`, `quality`, …
    Key(String),
}

/// The text to speak. A number, as mini-notation reads `"42"`, is spoken
/// as its digits, so `talkit("42")` says forty two.
fn spoken_text(text: Value) -> Value {
    match text {
        // `+ 0.0` turns -0 into 0, as JavaScript prints it.
        Value::F64(number) if number.is_finite() => Value::Str((number + 0.0).to_string().into()),
        other => other,
    }
}

/// Sets one field of the speech object of a hap:
/// `talkit: { text: "hello", pitch: 120 }`.
fn set_speech_field(hap: &Value, field: &Field, setting: &Value) -> Value {
    let Value::Object(mut controls) = rustel_core::materialize_js_value(hap) else {
        rustel_core::signal_query_error(|| "talkit expects object-valued haps".to_string());
        return Value::Undefined;
    };
    let setting = rustel_core::materialize_js_value(setting);
    if matches!(setting, Value::Undefined) {
        return Value::Object(controls);
    }
    let mut speech = match (controls.get("talkit"), field) {
        (Some(Value::Object(speech)), Field::Key(_)) => speech.clone(),
        _ => rustel_core::OrderedMap::new(),
    };
    match field {
        Field::Text => {
            speech.insert("text".into(), spoken_text(setting));
        }
        Field::Key(key) if key == "text" => {
            speech.insert("text".into(), spoken_text(setting));
        }
        Field::Key(key) => {
            speech.insert(key.clone(), setting);
        }
    }
    controls.insert("talkit".into(), Value::Object(speech));
    Value::Object(controls)
}

/// `.talkit(text, { quality: "sung" })`: the hap speaks the text through the
/// bundled speech synthesizer instead of playing a sample or a synth. Each
/// field of the object is a pattern, so a mini-notation string gives one
/// value to each event.
pub(super) fn speech_method<'js>(
    ctx: Ctx<'js>,
    this: rquickjs::function::This<rquickjs::Class<'js, NativePatternWrapper<'js>>>,
    args: rquickjs::function::Rest<rquickjs::Value<'js>>,
) -> NativeResult<'js> {
    let (receiver, sidecars) = {
        let wrapper = this.0.borrow();
        (wrapper.pattern.clone(), vec![Sidecar::of(&wrapper)])
    };
    install_speech(ctx, receiver, sidecars, args)
}

/// `talkit(text, { ... })` at the start of a chain: the text's own events,
/// each speaking its text.
pub(super) fn speech_free<'js>(
    ctx: Ctx<'js>,
    args: rquickjs::function::Rest<rquickjs::Value<'js>>,
) -> NativeResult<'js> {
    // Piped, the call speaks on the events of that pattern, as the method
    // does. The values are reference counted, so the copy is cheap.
    if let (Some((receiver, sidecar)), before) = super::piped(&args.0) {
        let before = rquickjs::function::Rest(before.to_vec());
        return install_speech(ctx, receiver, vec![sidecar], before);
    }
    let (text, mut sidecars) = speech_text(&ctx, &args)?;
    // The text pattern is the pattern: `talkit('hello there')` is one event
    // per cycle, and `talkit("my name is")` one event per word.
    let mut output = text.fmap_keeping_live(|value| {
        let mut speech = rustel_core::OrderedMap::new();
        speech.insert(
            "text".into(),
            spoken_text(rustel_core::materialize_js_value(value)),
        );
        Some(Value::object([("talkit".into(), Value::Object(speech))]))
    });
    if let Some(config) = super::settings(&ctx, &args.0, "talkit", EXAMPLE)? {
        output = speech_options(&ctx, output, &mut sidecars, config)?;
    }
    derive_wrapper(ctx, output, &sidecars)
}

/// The text argument as a pattern. A plain string, in single quotes, stays
/// whole with its spaces and punctuation, and so do the plain strings of an
/// array: `talkit(['hello there', 'hi'])` plays the whole phrases in turn
/// within the cycle. Anything else reifies: a double-quoted string is
/// mini-notation, as everywhere else, so `talkit("one two three")` gives one
/// word per event.
fn speech_text<'js>(
    ctx: &Ctx<'js>,
    args: &rquickjs::function::Rest<rquickjs::Value<'js>>,
) -> rquickjs::Result<(Pattern, Vec<Sidecar<'js>>)> {
    let literal = |value: &rquickjs::Value<'js>| -> rquickjs::Result<Pattern> {
        let text = value
            .as_string()
            .expect("caller checked is_string")
            .to_string()?;
        Ok(rustel_core::pure(Value::Str(text.into())))
    };
    let mut sidecars = Vec::new();
    match args.0.first() {
        Some(value) if value.is_string() => Ok((literal(value)?, sidecars)),
        Some(value) if value.as_array().is_some() => {
            let array = value.as_array().expect("checked");
            let mut parts = Vec::new();
            for element in array.iter::<rquickjs::Value>() {
                let element = element?;
                if element.is_string() {
                    parts.push(literal(&element)?);
                } else {
                    let (pattern, sidecar) = reify_bridged(ctx, &element)?;
                    sidecars.push(sidecar);
                    parts.push(pattern);
                }
            }
            Ok((rustel_core::fastcat(parts), sidecars))
        }
        Some(value) if !value.is_undefined() => {
            let (pattern, sidecar) = reify_bridged(ctx, value)?;
            sidecars.push(sidecar);
            Ok((pattern, sidecars))
        }
        _ => Err(rquickjs::Exception::throw_type(
            ctx,
            "talkit expects the text to speak, as in talkit('hello there')",
        )),
    }
}

/// The options object: each key becomes a field of the speech object, as a
/// pattern looked up per event.
fn speech_options<'js>(
    ctx: &Ctx<'js>,
    output: Pattern,
    sidecars: &mut Vec<Sidecar<'js>>,
    config: &rquickjs::Object<'js>,
) -> rquickjs::Result<Pattern> {
    let mut output = output;
    for entry in config.props::<String, rquickjs::Value>() {
        let (key, value) = entry?;
        let (value, sidecar) = reify_bridged(ctx, &value)?;
        sidecars.push(sidecar);
        let field = Field::Key(key);
        output = output.app_left_with_lookup(
            value,
            move |hap, setting| set_speech_field(hap, &field, setting),
            rustel_core::LookupFlow::Left,
        );
    }
    Ok(output)
}

fn install_speech<'js>(
    ctx: Ctx<'js>,
    receiver: Pattern,
    mut sidecars: Vec<Sidecar<'js>>,
    args: rquickjs::function::Rest<rquickjs::Value<'js>>,
) -> NativeResult<'js> {
    let (text, nested) = speech_text(&ctx, &args)?;
    sidecars.extend(nested);
    // The receiver keeps its structure; the text lands on each of its
    // events, looked up by time.
    let mut output = receiver.app_left_with_lookup(
        text,
        move |hap, text| set_speech_field(hap, &Field::Text, text),
        rustel_core::LookupFlow::Left,
    );
    if let Some(config) = super::settings(&ctx, &args.0, "talkit", EXAMPLE)? {
        output = speech_options(&ctx, output, &mut sidecars, config)?;
    }
    derive_wrapper(ctx, output, &sidecars)
}

/// Map a `.speak(lang, voice)` language value onto one `talkit` supports.
/// Unknown language codes fall back to English so shared strudel.cc scores
/// still speak instead of refusing the voice.
fn speak_language(setting: &Value) -> Option<&'static str> {
    let text = match setting {
        Value::Str(text) => text.as_str().trim(),
        _ => return None,
    };
    if text.is_empty() {
        return None;
    }
    let lowered = text.to_ascii_lowercase();
    if lowered == "spanish"
        || lowered == "es"
        || lowered.starts_with("es-")
        || lowered.starts_with("es_")
    {
        Some("es")
    } else {
        Some("en")
    }
}

/// Map a `.speak(lang, voice)` voice index or name onto one of `talkit`'s
/// built-in personalities. Browser voice names that `talkit` does not have
/// leave the default personality in place rather than failing.
fn speak_personality(setting: &Value) -> Option<&'static str> {
    let voices = rustel_core::reference::reference_choices("talkit", "config.personality")
        .map(|set| set.choices)
        .unwrap_or(&[]);
    if voices.is_empty() {
        return None;
    }
    match setting {
        Value::F64(number) if number.is_finite() => {
            let idx = (number.trunc() as i64).rem_euclid(voices.len() as i64) as usize;
            Some(voices[idx].value)
        }
        Value::Str(text) => {
            let trimmed = text.as_str().trim();
            if trimmed.is_empty() {
                return None;
            }
            if let Ok(number) = trimmed.parse::<f64>()
                && number.is_finite()
            {
                let idx = (number.trunc() as i64).rem_euclid(voices.len() as i64) as usize;
                return Some(voices[idx].value);
            }
            voices
                .iter()
                .find(|choice| choice.value.eq_ignore_ascii_case(trimmed))
                .map(|choice| choice.value)
        }
        _ => None,
    }
}

/// Convert a receiver hap value (typically a text/number pattern such as
/// `"hello world"` or `cat("one", "two")`, or a control object) into a
/// `talkit` control object.
fn hap_to_speak_object(hap: &Value) -> Value {
    let materialized = rustel_core::materialize_js_value(hap);
    match materialized {
        Value::Object(mut controls) => {
            let mut speech = match controls.get("talkit") {
                Some(Value::Object(speech)) => speech.clone(),
                _ => rustel_core::OrderedMap::new(),
            };
            if !speech.contains_key("text") {
                let candidate = controls
                    .get("text")
                    .or_else(|| controls.get("s"))
                    .or_else(|| controls.get("note"))
                    .or_else(|| controls.get("value"))
                    .cloned();
                if let Some(text) = candidate {
                    speech.insert("text".into(), spoken_text(text));
                }
            }
            controls.insert("talkit".into(), Value::Object(speech));
            Value::Object(controls)
        }
        Value::Undefined | Value::Null => Value::Undefined,
        other => {
            let mut speech = rustel_core::OrderedMap::new();
            speech.insert("text".into(), spoken_text(other));
            Value::object([("talkit".into(), Value::Object(speech))])
        }
    }
}

fn apply_speak_language(hap: &Value, setting: &Value) -> Value {
    let Value::Object(mut controls) = rustel_core::materialize_js_value(hap) else {
        return Value::Undefined;
    };
    let setting = rustel_core::materialize_js_value(setting);
    if let Some(lang) = speak_language(&setting) {
        let mut speech = match controls.get("talkit") {
            Some(Value::Object(speech)) => speech.clone(),
            _ => rustel_core::OrderedMap::new(),
        };
        speech.insert("language".into(), Value::Str(lang.into()));
        controls.insert("talkit".into(), Value::Object(speech));
    }
    Value::Object(controls)
}

fn apply_speak_voice(hap: &Value, setting: &Value) -> Value {
    let Value::Object(mut controls) = rustel_core::materialize_js_value(hap) else {
        return Value::Undefined;
    };
    let setting = rustel_core::materialize_js_value(setting);
    if let Some(voice) = speak_personality(&setting) {
        let mut speech = match controls.get("talkit") {
            Some(Value::Object(speech)) => speech.clone(),
            _ => rustel_core::OrderedMap::new(),
        };
        speech.insert("personality".into(), Value::Str(voice.into()));
        controls.insert("talkit".into(), Value::Object(speech));
    }
    Value::Object(controls)
}

fn apply_speak<'js>(
    ctx: Ctx<'js>,
    receiver: Pattern,
    mut sidecars: Vec<Sidecar<'js>>,
    lang: Option<&rquickjs::Value<'js>>,
    voice: Option<&rquickjs::Value<'js>>,
) -> NativeResult<'js> {
    let mut output = receiver.fmap_keeping_live(|value| Some(hap_to_speak_object(value)));
    if let Some(lang) = lang.filter(|v| !v.is_undefined() && !v.is_null()) {
        let (lang_pat, sidecar) = reify_bridged(&ctx, lang)?;
        sidecars.push(sidecar);
        output = output.app_left_with_lookup(
            lang_pat,
            apply_speak_language,
            rustel_core::LookupFlow::Left,
        );
    }
    if let Some(voice) = voice.filter(|v| !v.is_undefined() && !v.is_null()) {
        let (voice_pat, sidecar) = reify_bridged(&ctx, voice)?;
        sidecars.push(sidecar);
        output = output.app_left_with_lookup(
            voice_pat,
            apply_speak_voice,
            rustel_core::LookupFlow::Left,
        );
    }
    derive_wrapper(ctx, output, &sidecars)
}

/// `.speak(lang?, voice?)`: speak each event's text through the built-in
/// `talkit` speech synthesizer.
pub(super) fn speak_method<'js>(
    ctx: Ctx<'js>,
    this: rquickjs::function::This<rquickjs::Class<'js, NativePatternWrapper<'js>>>,
    args: rquickjs::function::Rest<rquickjs::Value<'js>>,
) -> NativeResult<'js> {
    let (receiver, sidecars) = {
        let wrapper = this.0.borrow();
        (wrapper.pattern.clone(), vec![Sidecar::of(&wrapper)])
    };
    apply_speak(ctx, receiver, sidecars, args.0.first(), args.0.get(1))
}

/// `speak(lang, voice, pat)`, or curried `speak(lang, voice)(pat)`. The voice
/// can be left out, as in `speak('es', s("hola"))`.
pub(super) fn speak_free<'js>(
    ctx: Ctx<'js>,
    args: rquickjs::function::Rest<rquickjs::Value<'js>>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    if args.0.len() >= 3 {
        let (receiver, sidecar) = reify_bridged(&ctx, &args.0[2])?;
        let wrapped = apply_speak(ctx, receiver, vec![sidecar], args.0.first(), args.0.get(1))?;
        return Ok(wrapped.into_value());
    }
    if let (Some((receiver, sidecar)), before) = super::piped_controls(&args.0)? {
        let wrapped = apply_speak(ctx, receiver, vec![sidecar], before.first(), None)?;
        return Ok(wrapped.into_value());
    }
    let lang = args.0.first().cloned();
    let voice = args.0.get(1).cloned();
    let curried = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, call_args: rquickjs::function::Rest<rquickjs::Value<'js>>| {
            let target = call_args
                .0
                .first()
                .cloned()
                .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
            let (receiver, sidecar) = reify_bridged(&ctx, &target)?;
            apply_speak(ctx, receiver, vec![sidecar], lang.as_ref(), voice.as_ref())
        },
    )?;
    Ok(curried.into_value())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Slot;
    use rustel_fraction::Fraction;
    use rustel_transpiler::TranspileOptions;

    fn runtime() -> JsRuntime {
        let runtime = JsRuntime::new().expect("runtime");
        runtime.install_semantic_bindings().expect("bindings");
        runtime
    }

    /// The speech objects of one cycle, in onset order.
    fn spoken(runtime: &JsRuntime, source: &str) -> Vec<Value> {
        runtime
            .evaluate_score(source, &TranspileOptions::default())
            .expect("evaluate");
        runtime
            .query(Slot::Active, 0, Fraction::ZERO, Fraction::ONE)
            .expect("query")
            .into_iter()
            .map(|hap| hap.value.clone())
            .collect()
    }

    fn text_of(value: &Value) -> String {
        value
            .get("talkit")
            .and_then(|speech| speech.get("text"))
            .and_then(Value::as_str)
            .expect("text")
            .to_owned()
    }

    #[test]
    fn single_quotes_speak_a_phrase_and_double_quotes_a_word_per_event() {
        let runtime = runtime();
        let haps = spoken(&runtime, r#"$: talkit('hello there, nice to meet you')"#);
        assert_eq!(haps.len(), 1);
        assert_eq!(text_of(&haps[0]), "hello there, nice to meet you");
        let haps = spoken(&runtime, r#"$: talkit("my name is skrillex")"#);
        let words: Vec<String> = haps.iter().map(text_of).collect();
        assert_eq!(words, ["my", "name", "is", "skrillex"]);
    }

    #[test]
    fn an_array_plays_whole_phrases_in_turn() {
        let runtime = runtime();
        let haps = spoken(
            &runtime,
            r#"$: talkit(['hello there', 'hi'], { q: "sung monotone" })"#,
        );
        assert_eq!(haps.len(), 2);
        assert_eq!(text_of(&haps[0]), "hello there");
        assert_eq!(text_of(&haps[1]), "hi");
        // The key lands as the score wrote it, so the shortcut `q` stays `q`;
        // the voice reads both spellings.
        let quality = |value: &Value| {
            value
                .get("talkit")
                .and_then(|speech| speech.get("q"))
                .and_then(Value::as_str)
                .expect("q")
                .to_owned()
        };
        assert_eq!(quality(&haps[0]), "sung");
        assert_eq!(quality(&haps[1]), "monotone");
    }

    #[test]
    fn options_land_on_the_speech_object() {
        let runtime = runtime();
        let haps = spoken(
            &runtime,
            r#"$: talkit('hola mundo', { personality: "little-robot", language: "es", pitch: 250 })"#,
        );
        let speech = haps[0]
            .get("talkit")
            .and_then(Value::as_object)
            .expect("speech");
        assert_eq!(
            speech.get("text").and_then(Value::as_str),
            Some("hola mundo")
        );
        assert_eq!(
            speech.get("personality").and_then(Value::as_str),
            Some("little-robot")
        );
        assert_eq!(speech.get("language").and_then(Value::as_str), Some("es"));
        assert_eq!(speech.get("pitch").and_then(Value::as_f64), Some(250.0));
    }

    #[test]
    fn a_method_speaks_on_the_receiver_s_events() {
        let runtime = runtime();
        let haps = spoken(&runtime, r#"$: s("bd hh").talkit('hello')"#);
        assert_eq!(haps.len(), 2);
        for hap in &haps {
            assert_eq!(text_of(hap), "hello");
            assert!(
                hap.get("s")
                    .and_then(Value::as_str)
                    .is_some_and(|name| name == "bd" || name == "hh")
            );
        }
    }

    #[test]
    fn numbers_are_spoken_as_their_digits() {
        let runtime = runtime();
        let haps = spoken(&runtime, r#"$: talkit("42")"#);
        assert_eq!(text_of(&haps[0]), "42");
        let haps = spoken(&runtime, r#"$: talkit(["4 0.5 7"])"#);
        let words: Vec<String> = haps.iter().map(text_of).collect();
        assert_eq!(words, ["4", "0.5", "7"]);
        let haps = spoken(&runtime, r#"$: s("bd").talkit("12")"#);
        assert_eq!(text_of(&haps[0]), "12");
        let haps = spoken(&runtime, r#"$: talkit("hi", { text: 7 })"#);
        assert_eq!(text_of(&haps[0]), "7");
        assert_eq!(spoken_text(Value::F64(-0.0)), Value::Str("0".into()));
    }

    #[test]
    fn a_missing_text_is_refused_at_construction() {
        let runtime = runtime();
        let error = runtime
            .evaluate_score(r#"$: talkit()"#, &TranspileOptions::default())
            .expect_err("no text");
        assert!(error.contains("the text to speak"), "{error}");
    }
}
