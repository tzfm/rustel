use super::*;
use rquickjs::function::Rest;
use rustel_core::reference::{ReferenceEntry, ReferenceParam};

const MAX_SOURCES: usize = 64;
const MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;
const SCOPE_POLICY: &str = "supercollider/scd/loadSuperCollider can define SynthDefs only during a Session-owned score or setup evaluation, not from raw code or query-time callbacks";

pub(crate) const REFERENCE_ENTRIES: &[ReferenceEntry] = &[ReferenceEntry {
    name: "supercollider",
    synonyms: &["scd", "loadSuperCollider"],
    summary: "define native SuperCollider SynthDefs inline in a Strudel score",
    description: "Compiles native SuperCollider SynthDef code before the score starts. Accepts a raw tagged template (preserving \\symbol backslashes verbatim) or a string argument (escaping symbols as \\\\name). Compiled SynthDef names can be played directly from Strudel patterns with .s(\"name\") or .scsynth(\"name\"). What the code plays itself, such as Pbind(...).play or Ndef(...).play, sounds beside the score. A compile error leaves the previous score playing.",
    params: &[ReferenceParam {
        name: "code",
        r#type: "string",
        description: "SuperCollider source declaring one or more SynthDefs.",
    }],
    examples: &[
        "scd`SynthDef(\\acid, { |out=0, freq=220, amp=0.3, cutoff=1200|\n  var env = EnvGen.kr(Env.perc(0.005, 0.25), doneAction: 2);\n  Out.ar(out, Pan2.ar(RLPF.ar(Saw.ar(freq), cutoff, 0.25) * env * amp, 0));\n}).add;`\nnote(\"c2 eb2 f2 g2\").s(\"acid\")",
        "supercollider`SynthDef(\\bell, { |out=0, freq=440, amp=0.2|\n  var env = EnvGen.kr(Env.perc(0.003, 0.6), doneAction: 2);\n  Out.ar(out, Pan2.ar(SinOsc.ar(freq) * env * amp, 0));\n}).add;`\nnote(\"c5 e5 g5\").s(\"bell\")",
    ],
    tags: &["audio", "supercollider"],
    no_autocomplete: false,
    deprecated: false,
    origin: "rustel",
}];

fn hr_effect<F>(f: F) -> F
where
    F: for<'js> Fn(Ctx<'js>, Rest<rquickjs::Value<'js>>) -> rquickjs::Result<rquickjs::Value<'js>>,
{
    f
}

const LIMIT_MESSAGE: &str = "SuperCollider inline requests exceed the host effect limit";

fn source_limit(ctx: &Ctx<'_>) -> rquickjs::Error {
    rquickjs::Exception::throw_range(ctx, LIMIT_MESSAGE)
}

fn source_text<'js>(ctx: &Ctx<'js>, args: &[rquickjs::Value<'js>]) -> rquickjs::Result<String> {
    template_source(
        ctx,
        args,
        TemplateMode::Raw,
        "supercollider",
        "SuperCollider code",
        MAX_SOURCE_BYTES,
        LIMIT_MESSAGE,
    )
}

pub(super) fn install<'js>(
    runtime: &JsRuntime,
    ctx: &Ctx<'js>,
    globals: &rquickjs::Object<'js>,
) -> Result<(), String> {
    let bridge = runtime.bridge();
    let policy = bridge.effect_policy.clone();
    let transaction = bridge.effect_transaction.clone();
    let refusal = bridge.effect_policy_refusal.clone();
    let function = Function::new(
        ctx.clone(),
        hr_effect(move |ctx, args| {
            if !policy.get().allows(EffectPolicy::SUPERCOLLIDER) {
                return Err(throw_effect_policy(
                    &ctx,
                    &refusal,
                    policy.get().refusal(SCOPE_POLICY),
                ));
            }
            let source = source_text(&ctx, &args.0)?;
            stage_effect(
                &ctx,
                &policy,
                EffectPolicy::SUPERCOLLIDER,
                &transaction,
                &refusal,
                SCOPE_POLICY,
                |ctx, effects| {
                    let used = effects
                        .supercollider
                        .iter()
                        .fold(0usize, |used, item| used.saturating_add(item.len()));
                    if effects.supercollider.len() >= MAX_SOURCES
                        || used.saturating_add(source.len()) > MAX_SOURCE_BYTES
                    {
                        return Err(source_limit(ctx));
                    }
                    effects
                        .supercollider
                        .try_reserve(1)
                        .map_err(|_| rquickjs::Error::Allocation)?;
                    effects.supercollider.push(source);
                    Ok(())
                },
            )?;
            // The code compiles with the score, so there is nothing to wait
            // for. Silence takes a label, as after `setcpm(30)`.
            Ok(derive_wrapper(ctx, rustel_core::silence(), &[])?.into_value())
        }),
    )
    .map_err(|error| error.to_string())?;
    configure_function(&function, "supercollider", 1, false).map_err(|error| error.to_string())?;
    globals
        .set("supercollider", function.clone())
        .map_err(|error| error.to_string())?;
    globals
        .set("scd", function.clone())
        .map_err(|error| error.to_string())?;
    globals
        .set("loadSuperCollider", function)
        .map_err(|error| error.to_string())?;
    Ok(())
}
