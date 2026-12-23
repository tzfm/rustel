use super::*;

/// What one argument of a plugin call sets in the plugin object of a hap.
enum Field {
    /// The plugin name. It starts a new object. A second `vst` call adds
    /// its object after the first: the effects of a note are a chain, in
    /// call order. A second `vsti` call replaces the first.
    Name(String),
    /// A key of the object the score wrote, and the id of the slider that
    /// is its value. `preset` is the name of a preset file. Each other key
    /// is a parameter of the plugin.
    Key(String, Option<String>),
}

/// Sets one field of a plugin object of a hap. An instrument has one
/// object under `vsti`. The effects are a list under `vst`, and a key goes
/// to the last object of the list:
/// `vsti: { name, preset, params: { key: value } }`, `vst: [{ name }, { name }]`.
/// A parameter whose value is a slider also names the slider:
/// `__rustel_sliders: { key: id }`.
fn set_plugin_field(hap: &Value, call: &str, field: &Field, setting: &Value) -> Value {
    let Value::Object(mut controls) = rustel_core::materialize_js_value(hap) else {
        rustel_core::signal_query_error(|| format!("{call} expects object-valued haps"));
        return Value::Undefined;
    };
    let setting = rustel_core::materialize_js_value(setting);
    if matches!(setting, Value::Undefined) {
        return Value::Object(controls);
    }
    let chain = call == "vst";
    let mut effects = match controls.get(call) {
        Some(Value::List(effects)) if chain => effects.to_vec(),
        _ => Vec::new(),
    };
    let held = if chain {
        effects.pop()
    } else {
        controls.get(call).cloned()
    };
    let mut plugin = match (held, field) {
        (Some(Value::Object(plugin)), Field::Key(..)) => plugin,
        (held, _) => {
            // A new name keeps the effect before it in the chain.
            effects.extend(held.filter(|_| chain));
            rustel_core::OrderedMap::new()
        }
    };
    match field {
        Field::Name(binding) => {
            plugin.insert("name".into(), setting);
            plugin.insert(
                "__rustel_binding".into(),
                Value::Str(binding.as_str().into()),
            );
        }
        Field::Key(key, _) if key == "preset" => {
            plugin.insert("preset".into(), setting);
        }
        Field::Key(key, slider) => {
            let mut params = match plugin.get("params") {
                Some(Value::Object(params)) => params.clone(),
                _ => rustel_core::OrderedMap::new(),
            };
            params.insert(key.clone(), setting);
            plugin.insert("params".into(), Value::Object(params));
            if let Some(slider) = slider {
                let mut sliders = match plugin.get("__rustel_sliders") {
                    Some(Value::Object(sliders)) => sliders.clone(),
                    _ => rustel_core::OrderedMap::new(),
                };
                sliders.insert(key.clone(), Value::Str(slider.as_str().into()));
                plugin.insert("__rustel_sliders".into(), Value::Object(sliders));
            }
        }
    }
    let plugin = Value::Object(plugin);
    let value = if chain {
        effects.push(plugin);
        Value::list(effects)
    } else {
        plugin
    };
    controls.insert(call.into(), value);
    Value::Object(controls)
}

/// `.vst(name, { param: value, preset: name })`: the note goes through an
/// effect plugin in its chain. `.vsti(name, { ... })`: an instrument plugin
/// makes the sound of the note. Each field of the object is a
/// pattern, so a slider or a mini-notation string gives one value to each
/// note.
pub(super) fn plugin_method<'js>(
    ctx: Ctx<'js>,
    this: rquickjs::function::This<rquickjs::Class<'js, NativePatternWrapper<'js>>>,
    args: rquickjs::function::Rest<rquickjs::Value<'js>>,
    call: &'static str,
) -> NativeResult<'js> {
    let (receiver, sidecars) = {
        let wrapper = this.0.borrow();
        (wrapper.pattern.clone(), vec![Sidecar::of(&wrapper)])
    };
    install_plugin(ctx, receiver, sidecars, args, call)
}

/// `vsti(name, { ... })` and `vst(name, { ... })` at the start of a chain:
/// one note for each cycle, with the plugin.
pub(super) fn plugin_free<'js>(
    ctx: Ctx<'js>,
    args: rquickjs::function::Rest<rquickjs::Value<'js>>,
    call: &'static str,
) -> NativeResult<'js> {
    let receiver = rustel_core::pure(Value::Object(rustel_core::OrderedMap::new()));
    install_plugin(ctx, receiver, Vec::new(), args, call)
}

/// A plugin call written as words, as Mondo and Tidal have no object: the
/// name, then a key and a value for each parameter, as `vst ott depth 0.6`.
/// The plugin goes on `onto`, or starts a line with one note for each cycle.
pub(in crate::install) fn plugin_from_words<'js>(
    ctx: Ctx<'js>,
    call: &'static str,
    language: &str,
    words: Vec<rquickjs::Value<'js>>,
    onto: Option<(Pattern, Sidecar<'js>)>,
) -> NativeResult<'js> {
    let mut words = words.into_iter();
    let Some(name) = words
        .next()
        .filter(|name| text_of(name).is_some_and(|name| !name.trim().is_empty()))
    else {
        return Err(rquickjs::Exception::throw_type(
            &ctx,
            &format!("{language}: {call} takes the name of one plugin, as {call} \"ott\""),
        ));
    };
    if !words.len().is_multiple_of(2) {
        return Err(rquickjs::Exception::throw_type(
            &ctx,
            &format!("{language}: each parameter of {call} needs a value"),
        ));
    }
    let mut args = vec![name];
    if words.len() > 0 {
        let config = rquickjs::Object::new(ctx.clone())?;
        while let (Some(key), Some(value)) = (words.next(), words.next()) {
            let key = text_of(&key).ok_or_else(|| {
                rquickjs::Exception::throw_type(
                    &ctx,
                    &format!("{language}: a parameter of {call} is named by a word, as \"depth\""),
                )
            })?;
            config.set(key, value)?;
        }
        args.push(config.into_value());
    }
    let (receiver, sidecars) = match onto {
        Some((pattern, sidecar)) => (pattern, vec![sidecar]),
        None => (
            rustel_core::pure(Value::Object(rustel_core::OrderedMap::new())),
            Vec::new(),
        ),
    };
    install_plugin(
        ctx,
        receiver,
        sidecars,
        rquickjs::function::Rest(args),
        call,
    )
}

/// The object of keys and values that `value` is, or `None` for a pattern, a
/// list or a function: JavaScript calls each of them an object too.
fn written_object<'a, 'js>(value: &'a rquickjs::Value<'js>) -> Option<&'a rquickjs::Object<'js>> {
    value
        .as_object()
        .filter(|_| !value.is_function() && !value.is_array() && unwrap_pattern(value).is_none())
}

fn install_plugin<'js>(
    ctx: Ctx<'js>,
    receiver: Pattern,
    mut sidecars: Vec<Sidecar<'js>>,
    args: rquickjs::function::Rest<rquickjs::Value<'js>>,
    call: &'static str,
) -> NativeResult<'js> {
    // The name is text, or a pattern of one text that never changes: Mondo
    // passes its arguments as patterns, and so does a double-quoted string.
    let name = args
        .0
        .first()
        .and_then(text_of)
        .filter(|name| !name.trim().is_empty());
    let Some(name) = name else {
        let forms = match args.0.first() {
            None => String::new(),
            // A pattern of names would choose a plugin per note, but a
            // plugin is set up once, when the score is built.
            Some(first) if unwrap_pattern(first).is_some() => format!(
                " A pattern of names cannot choose one: write one name, as .{call}(\"ott\"). \
                 A name with a space in a variable takes single quotes: 'serum 2'."
            ),
            Some(_) => format!(" Write the name in quotes, as .{call}(\"ott\")."),
        };
        return Err(rquickjs::Exception::throw_type(
            &ctx,
            &format!("{call} expects the name of a plugin as its first argument.{forms}"),
        ));
    };
    let config = match args.0.get(1).filter(|config| config.is_object()) {
        Some(config) => Some(written_object(config).ok_or_else(|| {
            rquickjs::Exception::throw_type(
                &ctx,
                &format!(
                    "{call} expects an object as its second argument, \
                     as .{call}(\"ott\", {{ depth: 0.6 }})"
                ),
            )
        })?),
        None => None,
    };
    let binding = with_bridge_frame(|frame: &BridgeFrame<'js>| frame.next_plugin_binding(&name))
        .flatten()
        .ok_or_else(|| {
            rquickjs::Exception::throw_type(
                &ctx,
                &format!("{call} must be built in the score or one of its callbacks"),
            )
        })?;
    let name = Value::Str(name.into());
    let field = Field::Name(binding);
    let mut output =
        receiver.fmap_keeping_live(move |hap| Some(set_plugin_field(hap, call, &field, &name)));
    if let Some(config) = config {
        let mut apply_field = |key: String, value: rquickjs::Value<'js>| -> rquickjs::Result<()> {
            let slider = slider_of(&value);
            let (value, sidecar) = reify_bridged(&ctx, &value)?;
            sidecars.push(sidecar);
            let field = Field::Key(key, slider);
            // The note keeps the live links of its own controls.
            output = output.app_left_with_lookup(
                value,
                move |hap, setting| set_plugin_field(hap, call, &field, setting),
                rustel_core::LookupFlow::Left,
            );
            Ok(())
        };
        for entry in config.props::<String, rquickjs::Value>() {
            let (key, value) = entry?;
            // `{ cc: { 1: 0.5, 64: "0 1" } }` expands into `cc1`, `cc64`, ...
            // when `cc` holds a plain JS map rather than a scalar or pattern,
            // so patterns and live `slider()` bindings work on every CC.
            if key == "cc"
                && let Some(cc_map) = written_object(&value)
            {
                for cc_entry in cc_map.props::<String, rquickjs::Value>() {
                    let (cc_key, cc_value) = cc_entry?;
                    let normalized = if !cc_key.is_empty()
                        && cc_key.bytes().all(|b| b.is_ascii_digit())
                        && cc_key.parse::<u16>().is_ok_and(|n| n <= 127)
                    {
                        format!("cc{cc_key}")
                    } else {
                        cc_key
                    };
                    apply_field(normalized, cc_value)?;
                }
                continue;
            }
            apply_field(key, value)?;
        }
    }
    derive_wrapper(ctx, output, &sidecars)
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

    fn bindings(runtime: &JsRuntime, source: &str) -> Vec<(String, Vec<String>)> {
        runtime
            .evaluate_score(source, &TranspileOptions::default())
            .expect("evaluate");
        query_bindings(runtime, 0)
    }

    fn query_bindings(runtime: &JsRuntime, cycle: i64) -> Vec<(String, Vec<String>)> {
        let (begin, end) = (Fraction::from(cycle), Fraction::from(cycle + 1));
        notes(runtime.query(Slot::Active, 0, begin, end).expect("query"))
    }

    /// The notes of the first cycle of the shadow of the active score.
    fn shadow_bindings(runtime: &JsRuntime) -> Vec<(String, Vec<String>)> {
        let budget = std::time::Duration::from_secs(1);
        let stopped = std::sync::atomic::AtomicBool::new(false);
        let cap = rustel_core::DEFAULT_HAP_BUDGET;
        let shadow = runtime.query_shadow(Fraction::ZERO, Fraction::ONE, budget, cap, &stopped);
        notes(shadow.expect("shadow"))
    }

    /// The lane tag and the plugin bindings of each note.
    fn notes(haps: Vec<Hap>) -> Vec<(String, Vec<String>)> {
        haps.into_iter()
            .map(|hap| {
                let Value::Object(controls) = hap.value else {
                    panic!("object hap");
                };
                let lane = match controls.get("__rustel_lane") {
                    Some(Value::Str(lane)) => lane.to_string(),
                    None => String::new(),
                    _ => panic!("lane tag"),
                };
                let ids = plugins(&controls)
                    .into_iter()
                    .map(|plugin| {
                        let Some(Value::Str(binding)) = plugin.get("__rustel_binding") else {
                            panic!("binding");
                        };
                        binding.to_string()
                    })
                    .collect();
                (lane, ids)
            })
            .collect()
    }

    /// The sliders each plugin of each note of the first cycle names, as
    /// `key:id`.
    fn sliders(runtime: &JsRuntime) -> Vec<Vec<String>> {
        let haps = runtime.query(Slot::Active, 0, Fraction::ZERO, Fraction::ONE);
        haps.expect("query")
            .into_iter()
            .map(|hap| {
                let Value::Object(controls) = hap.value else {
                    panic!("object hap");
                };
                plugins(&controls)
                    .into_iter()
                    .map(|plugin| plugin.get("__rustel_sliders").map(Value::show))
                    .map(Option::unwrap_or_default)
                    .collect()
            })
            .collect()
    }

    /// The plugin objects of a note: the instrument, then the effects.
    fn plugins(controls: &rustel_core::OrderedMap) -> Vec<&rustel_core::OrderedMap> {
        let mut plugins: Vec<_> = controls.get("vsti").into_iter().collect();
        if let Some(Value::List(effects)) = controls.get("vst") {
            plugins.extend(effects.iter());
        }
        plugins
            .into_iter()
            .map(|plugin| {
                let Value::Object(plugin) = plugin else {
                    panic!("plugin object");
                };
                plugin
            })
            .collect()
    }

    #[test]
    fn plugin_bindings_distinguish_constructions_and_survive_control_edits() {
        let runtime = runtime();
        let source = r#"
          const fx = pattern => pattern.vst("effect", {drive: .2});
          lead: stack(fx(note("c3")), fx(note("e3"))).vst("tail").orbit(1);
          bass: note("g2").vsti("synth");
          $: s("bd");
        "#;
        // A labeled statement gives its plugin notes the tag `#<number>`. With
        // no lane numbers from the host, the number is the place of the
        // statement.
        let expected = vec![
            ("#0".into(), vec!["p0".into(), "p2".into()]),
            ("#0".into(), vec!["p1".into(), "p2".into()]),
            ("#1".into(), vec!["p3".into()]),
            (String::new(), vec![]),
        ];
        assert_eq!(bindings(&runtime, source), expected);
        assert_eq!(
            bindings(
                &runtime,
                &source.replace(".2", ".7").replace("orbit(1)", "orbit(2)")
            ),
            expected
        );

        // A slider that is the value of a key names its id beside the
        // params. A slider in an expression, with a time transform or as the
        // preset names none. The lane tag and the binding stay.
        let one = ("#0".to_owned(), vec!["p0".to_owned()]);
        for (config, named) in [
            ("{ gain: sliderWithID('g', 1) }", "gain:g"),
            (
                "{ gain: sliderWithID('g', 1), mix: sliderWithID('m', .5) }",
                "gain:g mix:m",
            ),
            ("{ gain: sliderWithID('g', 1).mul(1) }", ""),
            ("{ gain: sliderWithID('g', 1).fast(2) }", ""),
            ("{ preset: sliderWithID('g', 1) }", ""),
        ] {
            let source = format!(r#"lead: note("c3 e3").vst("effect", {config});"#);
            let notes = bindings(&runtime, &source);
            assert_eq!(notes, [one.clone(), one.clone()], "{config}");
            assert_eq!(sliders(&runtime), [[named], [named]], "{config}");
        }
        // One slider in a variable on 2 keys of 2 plugins names the key of
        // each plugin.
        let shared = r#"
          const level = sliderWithID('level', .5);
          lead: note("c3").vsti("synth", { gain: level }).vst("effect", { mix: level });
        "#;
        let both = ("#0".to_owned(), vec!["p0".to_owned(), "p1".to_owned()]);
        assert_eq!(bindings(&runtime, shared), [both]);
        assert_eq!(sliders(&runtime), [["gain:level", "mix:level"]]);

        // The evaluation gives the plugin name of each call that ran, one
        // time each, in call order: a call in a helper, in a callback, with
        // a name from a variable, and in a muted lane. A name in a comment
        // or in a branch that does not run is not a call.
        let ran = |source: &str| {
            let budget = std::time::Duration::from_secs(1);
            let stopped = std::sync::atomic::AtomicBool::new(false);
            let options = TranspileOptions::default();
            let evaluated =
                runtime.evaluate_score_with_effects_cancellable(source, &options, budget, &stopped);
            evaluated.expect("evaluate").1.plugins
        };
        assert_eq!(ran(source), ["effect", "tail", "synth"]);
        let calls = r#"
          const name = 'named';
          // $: note("c3").vst("comment");
          if (false) note("c3").vst("branch");
          lead: s("bd").every(2, x => x.vst("callback"));
          _bass: note("g2").vsti(name);
        "#;
        assert_eq!(ran(calls), ["callback", "named"]);

        let reused = bindings(
            &runtime,
            r#"const fx = note("c3").vst("effect");
               one: stack(fx, fx); two: fx; $: fx; $: fx;"#,
        );
        assert_eq!(
            reused,
            vec![
                ("#0".into(), vec!["p0".into()]),
                ("#0".into(), vec!["p0".into()]),
                ("#1".into(), vec!["p0".into()]),
                ("#2".into(), vec!["p0".into()]),
                ("#3".into(), vec!["p0".into()])
            ]
        );

        // The lane tag of each note of `lanes`, for the lane numbers of a
        // host.
        let lane_tags = |lanes: &str, numbers: &[u64]| -> Vec<String> {
            let options = TranspileOptions {
                lane_numbers: numbers.to_vec(),
                ..TranspileOptions::default()
            };
            let source = format!(r#"const fx = note("c3").vst("effect"); {lanes}"#);
            runtime.evaluate_score(&source, &options).expect("evaluate");
            let notes = query_bindings(&runtime, 0);
            notes.into_iter().map(|(lane, _)| lane).collect()
        };
        // The tag has the lane number of the host. A lane above changes no
        // tag below.
        assert_eq!(lane_tags("lead: fx; $: fx;", &[4, 1000]), ["#4", "#1000"]);
        assert_eq!(
            lane_tags("$: fx; lead: fx; $: fx;", &[5_000_000_000, 4, 1000]),
            ["#5000000000", "#4", "#1000"]
        );
        // A lane with no number keeps its run-time name, and the `$` count
        // goes on. The last lane of a name gives the tag. The solo rule reads
        // the name.
        for (lanes, tags) in [
            ("$: fx; fx.p('$'); fx.p('hand');", vec!["#0", "$1", "hand"]),
            ("lead: fx; fx.p('lead');", vec!["lead"]),
            ("fx.p('lead'); lead: fx;", vec!["#0"]),
            ("lead: fx; S$: fx;", vec!["#1"]),
        ] {
            assert_eq!(lane_tags(lanes, &[]), tags, "{lanes}");
        }

        // A muted lane and the lanes a solo drops are in the shadow of the
        // score, with the tag and the bindings each note has when it plays.
        // The callback of `lead` runs in the shadow query too.
        let shadow = |source: &str| {
            ran(source);
            shadow_bindings(&runtime)
        };
        let note = |lane: &str, ids: &[&str]| {
            let ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
            (lane.to_owned(), ids)
        };
        let (lead, bass, drums) = (
            note("#0", &["p0"]),
            note("#1", &["p1"]),
            note("#2", &["p2"]),
        );
        let lanes = r#"
          lead: note("c3").vst("effect").fmap(v => ({ ...v }));
          bass: note("g2").vsti("synth");
          $: s("bd").vst("tail");
        "#;
        let played = [lead.clone(), bass.clone(), drums.clone()];
        assert_eq!(bindings(&runtime, lanes), played);
        assert!(shadow_bindings(&runtime).is_empty());
        let quiet = lanes.replace(r#"("synth")"#, r#"("synth").q()"#);
        for (marked, notes) in [
            (lanes.replace("bass:", "_bass:"), vec![bass.clone()]),
            (quiet.clone(), vec![bass.clone()]),
            (quiet.replace("bass:", "_bass:"), vec![bass.clone()]),
            (lanes.replace("$:", "S$:"), vec![lead, bass]),
        ] {
            assert_eq!(shadow(&marked), notes, "{marked}");
        }
        // `all` runs on the shadow again from the bindings of its first run,
        // with no console line. A note of a lane with no plugin of its own
        // has no tag, as when it plays.
        let all = r#"
          all(x => (console.log('all'), x.vst("tail")));
          $: note("c3").vsti("synth");
          $: note("e3").vsti("synth");
          $: s("bd");
        "#;
        let (synth, drums) = (note("#1", &["p1", "p2"]), note("", &["p2"]));
        let played = [note("#0", &["p0", "p2"]), synth.clone(), drums.clone()];
        assert_eq!(bindings(&runtime, all), played);
        assert_eq!(runtime.take_logs(), ["all"]);
        let muted = all
            .replace(r#"$: note("e3")"#, r#"_$: note("e3")"#)
            .replace("$: s(", "_$: s(");
        assert_eq!(shadow(&muted), [synth, drums]);
        assert_eq!(runtime.take_logs(), ["all"]);
        // `each` runs per lane before stacking in the shadow too, with no
        // second console line, followed by `all`.
        let each_and_all = r#"
          each(x => (console.log('each'), x.fast(2)));
          all(x => (console.log('all'), x.vst("tail")));
          $: note("c3").vsti("synth");
          _$: note("e3").vsti("synth");
        "#;
        let expected_shadow = [note("#1", &["p1", "p2"]), note("#1", &["p1", "p2"])];
        assert_eq!(shadow(each_and_all), expected_shadow);
        assert_eq!(
            query_bindings(&runtime, 0),
            [note("#0", &["p0", "p2"]), note("#0", &["p0", "p2"])]
        );
        assert_eq!(runtime.take_logs(), ["each", "all"]);
        // A throw of the second run drops the shadow, and the score plays.
        let again = r#"
          let runs = 0;
          all(x => { if (runs++) throw new Error('again'); return x; });
          $: note("c3").vsti("synth");
          _$: note("e3").vsti("synth");
        "#;
        assert!(shadow(again).is_empty());
        assert_eq!(query_bindings(&runtime, 0), [note("#0", &["p0"])]);
        let each_again = r#"
          let runs = 0;
          each(x => { if (runs++) throw new Error('again'); return x; });
          $: note("c3").vsti("synth");
          _$: note("e3").vsti("synth");
        "#;
        assert!(shadow(each_again).is_empty());
        assert_eq!(query_bindings(&runtime, 0), [note("#0", &["p0"])]);
        // A second run with no time left before the deadline gives no
        // shadow, and the score plays.
        let slow = r#"
          all(x => { const end = Date.now() + 600; while (Date.now() < end) {} return x; });
          $: note("c3").vsti("synth");
          _$: note("e3").vsti("synth");
        "#;
        assert!(shadow(slow).is_empty());
        assert_eq!(query_bindings(&runtime, 0), [note("#0", &["p0"])]);
        // The shadow query writes no console line, and a throw in it is in no
        // report.
        for source in [
            r#"$: s("hh"); _$: note("c3").vsti("synth").fmap(v => { console.log('lane'); throw new Error('lane'); });"#,
            r#"all(x => x.fmap(v => { console.log('all'); throw new Error('all'); })); _$: note("c3").vsti("synth");"#,
        ] {
            assert!(shadow(source).is_empty(), "{source}");
            assert!(runtime.take_logs().is_empty(), "{source}");
            assert_eq!(runtime.take_query_throw(), None, "{source}");
            assert_eq!(rustel_core::take_query_contained_throw(), None, "{source}");
            assert_eq!(rustel_core::take_query_callback_failure(), None, "{source}");
        }

        // A score with no plugin call has no shadow. A muted `$` lane with no
        // statement is not in it, and a muted name with no statement has the
        // tag it has when it plays.
        assert!(shadow(r#"$: s("hh"); _$: s("bd");"#).is_empty());
        assert!(shadow(r#"$: s("hh").vst("tail"); note("g2").vsti("synth").p('_$');"#).is_empty());
        let hand = r#"note("g2").vsti("synth").p('hand');"#;
        assert_eq!(bindings(&runtime, hand), [note("hand", &["p0"])]);
        assert_eq!(
            shadow(&hand.replace("hand", "_hand")),
            [note("hand", &["p0"])]
        );
        // The shadow is on a wrapper of its own: the one shared silence a
        // muted lane returns keeps none.
        assert_eq!(
            shadow(r#"_$: note("g2").vsti("synth");"#),
            [note("#0", &["p0"])]
        );
        assert!(shadow("silence").is_empty());
        // Only the lane call right after a `.q()` keeps its pattern, and only
        // when that lane plays the silence of the `.q()`. Each evaluation
        // starts with no `.q()`.
        for source in [
            r#"const a = note("c3").vsti("synth").q(); const b = s("bd").vst("tail").q(); $: a; $: b;"#,
            r#"const a = note("c3").vsti("synth").q(); $: s("hh"); $: silence;"#,
            r#"$: s("hh").vst("tail"); note("c3").vsti("synth").q();"#,
            r#"$: silence; $: s("hh").vst("tail");"#,
        ] {
            assert!(shadow(source).is_empty(), "{source}");
        }
    }

    /// A plugin name in Mondo is a bare word or quoted, though the word
    /// is the name of a Strudel function, as `delay` is.
    #[test]
    fn a_mondo_plugin_name_may_be_a_bare_word() {
        let runtime = runtime();
        for source in [
            "mondo `\n$ n [1 6]\n# scale c:dorian\n# vsti surge\n# vst delay\n`",
            "mondo `\n$ n [1 6]\n# scale c:dorian\n# vsti \"surge\"\n# vst 'delay'\n`",
        ] {
            runtime
                .evaluate_score(source, &TranspileOptions::default())
                .unwrap_or_else(|error| panic!("{source}: {error}"));
            let haps = runtime
                .query(Slot::Active, 0, Fraction::ZERO, Fraction::ONE)
                .expect("query");
            assert_eq!(haps.len(), 2, "{source}");
            for hap in haps {
                let shown = hap.value.to_string();
                assert!(shown.contains("vsti:{name:surge"), "{shown}");
                assert!(shown.contains("vst:[{name:delay"), "{shown}");
            }
        }
    }

    /// Mondo and Tidal have no object to hold parameters, so a key and a
    /// value follow the name for each one, as `vst ott depth 0.6`: a key is
    /// a word, even one Strudel has a function for, and a value is a pattern.
    #[test]
    fn a_plugin_in_words_takes_its_parameters_as_keys_and_values() {
        let runtime = runtime();
        let shown = |source: &str| {
            runtime
                .evaluate_score(source, &TranspileOptions::default())
                .unwrap_or_else(|error| panic!("{source}: {error}"));
            runtime
                .query(Slot::Active, 0, Fraction::ZERO, Fraction::ONE)
                .expect("query")
                .into_iter()
                .map(|hap| hap.value.to_string())
                .collect::<Vec<_>>()
        };
        for source in [
            "mondo`s [bd bd] # vst ott depth 0.6 mix [0.2 0.8] delay 0.3`",
            r#"tidal`s "bd bd" # vst "ott" "depth" 0.6 "mix" "0.2 0.8" "delay" 0.3`"#,
        ] {
            let piped = shown(source);
            assert_eq!(piped.len(), 2, "{piped:?}");
            assert!(
                piped[0].contains("params:{depth:0.6 mix:0.2 delay:0.3}"),
                "{piped:?}"
            );
            assert!(
                piped[1].contains("params:{depth:0.6 mix:0.8 delay:0.3}"),
                "{piped:?}"
            );
        }
        for source in [
            r#"mondo`vsti dexed preset "Dark Bass" # note c3`"#,
            r#"tidal`vsti "dexed" "preset" "Dark Bass" # note "c3"`"#,
        ] {
            let alone = shown(source);
            assert!(alone[0].contains("vsti:{name:dexed"), "{alone:?}");
            assert!(alone[0].contains("preset:Dark Bass"), "{alone:?}");
        }
        for (source, message) in [
            ("mondo`s bd # vst ott depth`", "needs a value"),
            (r#"tidal`s "bd" # vst "ott" "depth"`"#, "needs a value"),
            ("tidal`s \"bd\" # vst ott`", "in quotes"),
        ] {
            let error = runtime
                .evaluate_score(source, &TranspileOptions::default())
                .expect_err(source);
            assert!(error.contains(message), "{error}");
        }
    }

    /// Text in double quotes in a variable turns into a pattern of that
    /// one text, which names the plugin as single quotes do. A pattern of
    /// names that changes cannot, and the call says what works.
    #[test]
    fn a_plugin_name_is_text_or_a_pattern_of_one_text() {
        let runtime = runtime();
        for source in [
            r#"const fx = "ott"; s("bd").vst(fx)"#,
            r#"const fx = 'ott'; s("bd").vst(fx)"#,
        ] {
            assert_eq!(bindings(&runtime, source)[0].1.len(), 1, "{source}");
        }
        let error = runtime
            .evaluate_score(
                r#"const fx = "<ott comp>"; s("bd").vst(fx)"#,
                &TranspileOptions::default(),
            )
            .expect_err("a pattern of names is no plugin name");
        assert!(error.contains("A pattern of names"), "{error}");
        assert!(error.contains(".vst(\"ott\")"), "{error}");
        // Double quotes split a name with a space into two words.
        let error = runtime
            .evaluate_score(
                r#"const synth = "serum 2"; note("c3").vsti(synth)"#,
                &TranspileOptions::default(),
            )
            .expect_err("two words are no plugin name");
        assert!(error.contains("single quotes: 'serum 2'"), "{error}");
    }

    /// A pattern, a list and a function are objects to JavaScript. Their own
    /// properties are no parameters of the plugin.
    #[test]
    fn the_parameters_of_a_plugin_are_one_written_object() {
        let runtime = runtime();
        for config in ["\"0.5\"", "sine", "[0.5]", "x => x"] {
            let error = runtime
                .evaluate_score(
                    &format!("s(\"bd\").vst(\"ott\", {config})"),
                    &TranspileOptions::default(),
                )
                .expect_err(config);
            assert!(
                error.contains("vst expects an object as its second argument"),
                "{config}: {error}"
            );
        }
    }

    /// Mondo passes every argument as a pattern, so a plugin name arrives
    /// as a pattern of one name: it names the plugin as text does, for an
    /// effect chain and for an instrument, piped or on its own. A Tidal
    /// name with a space is one name.
    #[test]
    fn a_mondo_score_names_its_plugins() {
        let runtime = runtime();
        for source in [
            "mondo`s bd # vst ott # vst comp`",
            r#"tidal`s "bd" # vst "ott" # vst "comp"`"#,
            r#"tidal`every 1 (# vst "comp") $ s "bd" # vst "ott"`"#,
            r#"tidal`every 1 (|> vst "comp") $ s "bd" |> vst "ott"`"#,
            r#"tidal`s "bd" |>| vst "ott" > vst "comp"`"#,
            r#"tidal`s "bd" >| vst "ott" ||> vst "comp"`"#,
        ] {
            let chain = bindings(&runtime, source);
            assert_eq!(chain.len(), 1, "{chain:?}");
            assert_eq!(chain[0].1.len(), 2, "two effects: {source}");
        }
        let instrument = bindings(&runtime, "mondo`note c3 # vsti dexed`");
        assert_eq!(instrument.len(), 1, "{instrument:?}");
        assert_eq!(instrument[0].1.len(), 1, "{instrument:?}");
        let alone = bindings(&runtime, "mondo`vsti dexed # note c3`");
        assert_eq!(alone[0].1.len(), 1, "{alone:?}");
        for source in [
            r#"mondo`note [c2 eb2 g2] # vsti "serum 2" # vst ott`"#,
            r#"tidal`note "c2 eb2 g2" # vsti "serum 2" # vst "ott"`"#,
        ] {
            let quoted = bindings(&runtime, source);
            assert_eq!(quoted.len(), 3, "{quoted:?}");
            assert_eq!(
                quoted[0].1.len(),
                2,
                "an instrument and an effect: {quoted:?}"
            );
        }
    }

    #[test]
    fn query_callbacks_can_select_prebuilt_plugin_patterns() {
        let runtime = runtime();
        for source in [
            r#"pure(0).bind(() => fx)"#,
            r#"s("bd").sometimesBy(1, () => fx)"#,
            r#"s("bd").when(true, () => fx)"#,
        ] {
            let source = format!("const fx = s('sd').vst('effect'); {source}");
            assert_eq!(
                bindings(&runtime, &source),
                vec![(String::new(), vec!["p0".into()])]
            );
            let later = runtime
                .query(Slot::Active, 0, Fraction::ONE, Fraction::from(2))
                .expect("later query");
            assert_eq!(later.len(), 1, "{source}");
            assert!(runtime.take_logs().is_empty(), "{source}");
        }
        for source in [
            r#"s("bd").when(true, x => x.vst("effect"))"#,
            r#"s("bd")._when(true, x => x.vst("effect"))"#,
        ] {
            let first = bindings(&runtime, source);
            assert_eq!(first.len(), 1, "{source}");
            assert_eq!(first[0].1.len(), 1, "{source}");
            assert_eq!(query_bindings(&runtime, 1), first, "{source}");
        }
    }

    #[test]
    fn query_callbacks_keep_plugin_bindings_across_queries_and_edits() {
        let runtime = runtime();
        for source in [
            r#"pure(0).bind(() => s("bd").vst("effect", {drive: .2}).orbit(1))"#,
            r#"s("bd").sometimesBy(1, x => x.vst("effect", {drive: .2}).orbit(1))"#,
            r#"pure(0).bind(() => note("c3").vsti("synth", {drive: .2}).orbit(1))"#,
            r#"pure(0).bind(() => pure(0).bind(() => s("bd").vst("effect", {drive: .2}).orbit(1)))"#,
        ] {
            let first = bindings(&runtime, source);
            assert_eq!(first.len(), 1, "{source}");
            assert_eq!(first[0].1.len(), 1, "{source}");
            for cycle in [0, 1, 3, 0] {
                assert_eq!(query_bindings(&runtime, cycle), first, "{source}");
            }
            assert_eq!(
                bindings(
                    &runtime,
                    &source.replace(".2", ".7").replace("orbit(1)", "orbit(2)")
                ),
                first,
                "{source}"
            );
            runtime.snapshot_active_as_last_good();
            bindings(&runtime, r#"s("bd").vst("unrelated")"#);
            runtime.restore_last_good_active().expect("restore graph");
            assert_eq!(query_bindings(&runtime, 2), first, "{source}");
            assert!(runtime.take_logs().is_empty(), "{source}");
        }
        let branches = bindings(
            &runtime,
            r#"stack(
            pure(0).bind(() => s("bd").vst("effect")),
            pure(0).bind(() => s("sd").vst("effect")))"#,
        );
        assert_eq!(branches.len(), 2);
        assert_ne!(branches[0].1, branches[1].1);
        assert_eq!(query_bindings(&runtime, 1), branches);

        runtime
            .evaluate_prelude(
                r#"globalThis.prebuiltFx = pure(0).bind(() => s("sd").vst("effect"));"#,
                &TranspileOptions::default(),
                std::time::Duration::from_secs(1),
            )
            .expect("setup callback");
        let first = bindings(&runtime, "prebuiltFx.orbit(1)");
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].1.len(), 1);
        assert_eq!(bindings(&runtime, "prebuiltFx.orbit(2)"), first);
        assert_eq!(query_bindings(&runtime, 1), first);
    }

    #[test]
    fn cc_map_keeps_sliders_and_plugin_modulators_keep_raw_subcontrol() {
        let runtime = runtime();
        let query_one = |source: &str| {
            runtime
                .evaluate_score(source, &TranspileOptions::default())
                .expect("evaluate");
            let Value::Object(controls) = runtime
                .query(Slot::Active, 0, Fraction::ZERO, Fraction::ONE)
                .expect("query")
                .into_iter()
                .next()
                .expect("hap")
                .value
            else {
                panic!("object hap");
            };
            controls
        };

        // Slider inside `{ cc: { ... } }` registers as live; scalar `cc` stays a param.
        let controls = query_one(r#"note("c3").vsti("synth", { cc: { 1: slider(0.25, 0, 1) } })"#);
        let Value::Object(vsti) = controls.get("vsti").expect("vsti") else {
            panic!("vsti");
        };
        let Value::Object(sliders) = vsti.get("__rustel_sliders").expect("sliders") else {
            panic!("sliders");
        };
        assert!(sliders.get("cc1").is_some());

        let scalar = query_one(r#"note("c3").vsti("synth", { cc: 0.7 })"#);
        let Value::Object(vsti) = scalar.get("vsti").expect("vsti") else {
            panic!("vsti");
        };
        let Value::Object(params) = vsti.get("params").expect("params") else {
            panic!("params");
        };
        assert_eq!(params.get("cc"), Some(&Value::F64(0.7)));

        // Plugin `subControl` is not rewritten through Strudel aliases (`LPF` != `cutoff`).
        let modulated =
            query_one(r#"note("c3").vsti("synth", { LPF: 0.4 }).lfo({ sc: "LPF", da: 0.2 })"#);
        let Value::Object(lfos) = modulated.get("lfo").expect("lfo") else {
            panic!("lfo");
        };
        let Value::Object(entry) = lfos.get("0").expect("lfo 0") else {
            panic!("lfo 0");
        };
        assert_eq!(entry.get("control"), Some(&Value::Str("vsti".into())));
        assert_eq!(entry.get("subControl"), Some(&Value::Str("LPF".into())));
    }
}
