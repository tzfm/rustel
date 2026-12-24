//! End-to-end runtime coverage for `.speak()`, `aliasBank()`, `getDuration()`/`getDur()`,
//! `theme()`, and `.fscope()`/`._fscope()`.

use rustel_core::Value;
use rustel_fraction::Fraction;
use rustel_runtime::{ScoreSampleAccess, Session, SessionConfig, ui_events};

fn write_test_wav(path: &std::path::Path, sample_rate: u32, frames: u32) {
    let channels: u16 = 1;
    let bits_per_sample: u16 = 16;
    let byte_rate = sample_rate * u32::from(channels) * u32::from(bits_per_sample / 8);
    let block_align = channels * (bits_per_sample / 8);
    let data_bytes = frames * u32::from(block_align);
    let riff_size = 36 + data_bytes;

    let mut out = Vec::with_capacity((44 + data_bytes) as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for i in 0..frames {
        let phase = (i as f32 / sample_rate as f32) * 440.0 * std::f32::consts::TAU;
        let sample = (phase.sin() * 12000.0) as i16;
        out.extend_from_slice(&sample.to_le_bytes());
    }
    std::fs::write(path, out).expect("write wav");
}

#[test]
fn speak_renders_audible_native_talkit_speech() {
    let mut session = Session::new().expect("session");
    session.enable_default_samples().expect("default samples");
    session
        .evaluate(r#""hello rustel".speak("en", 0)"#)
        .expect("evaluate .speak()");
    let pcm = session.render_pcm(1.5).expect("render speech pcm");
    let peak = pcm.iter().copied().map(f32::abs).fold(0.0_f32, f32::max);
    assert!(
        peak > 0.01,
        "expected audible speech audio from .speak(), got peak {peak}"
    );
}

#[test]
fn alias_bank_resolves_custom_bank_names_and_enforces_url_access_policy() {
    let mut config = SessionConfig::default();
    config.score_sample_access = ScoreSampleAccess::denied();
    let mut session = Session::with_config(config).expect("session");
    session.enable_default_samples().expect("default samples");

    // Inline aliasBank maps require no network/file access and resolve bundled kits.
    session
        .evaluate(
            r#"
              aliasBank('RolandTR909', 'mycustom909');
              aliasBank({ RolandTR808: ['my808a', 'my808b'] });
              stack(s("bd").bank("mycustom909"), s("sd").bank("my808b"))
            "#,
        )
        .expect("evaluate inline aliasBank");

    let pcm = session.render_pcm(1.0).expect("render aliased banks");
    let peak = pcm.iter().copied().map(f32::abs).fold(0.0_f32, f32::max);
    assert!(
        peak > 0.01,
        "expected audible audio from aliased banks, got peak {peak}"
    );

    // Remote URL aliasBank must remain gated by ScoreSampleAccess::denied().
    let _ = session.take_diagnostics();
    session
        .evaluate(
            r#"
              aliasBank('https://unauthorized.example/aliases.json');
              s("bd")
            "#,
        )
        .expect("evaluate score with remote aliasBank");
    let diags = session.take_diagnostics();
    assert!(
        diags.iter().any(|diag| diag.message.contains("aliasBank")
            || diag.message.contains("unauthorized.example")
            || diag.message.contains("host")),
        "expected access-policy diagnostic for denied remote aliasBank URL: {diags:?}"
    );
}

#[test]
fn a_duration_lookup_starts_the_library_that_waits() {
    let set = tempfile::tempdir().expect("set folder");
    std::fs::create_dir(set.path().join("clip")).expect("folder of the sound");
    write_test_wav(&set.path().join("clip/one.wav"), 48_000, 24_000);
    let mut config = SessionConfig::default();
    config.set_folder = Some(set.path().into());
    let mut session = Session::with_config(config).expect("session");
    session.enable_default_samples_for_durations();

    session
        .evaluate("// getDuration('clip')\nnote('c3')")
        .expect("a score with no lookup");
    assert!(session.sample_library().is_none());

    // The text does not show the name of the function.
    session
        .evaluate("const ask = globalThis['get' + 'Duration']; pure(await ask('clip'))")
        .expect("a lookup by a name that the score builds");
    let haps = session.query(Fraction::ZERO, Fraction::ONE).expect("query");
    let clip = haps[0].value.as_f64().expect("seconds");
    assert!((clip - 0.5).abs() < 0.005, "clip lasts {clip} s");
    assert!(session.sample_library().is_some());
}

#[test]
fn get_duration_and_get_dur_return_real_bundled_and_local_sample_durations() {
    let dir = tempfile::tempdir().expect("tempdir");
    // 24,000 frames @ 48,000 Hz = exact 0.500 seconds.
    write_test_wav(&dir.path().join("clip.wav"), 48_000, 24_000);
    std::fs::write(
        dir.path().join("strudel.json"),
        r#"{ "clip": ["clip.wav"] }"#,
    )
    .expect("write manifest");

    let mut config = SessionConfig::default();
    let mut access = ScoreSampleAccess::denied();
    access
        .permit_local_root(dir.path())
        .expect("permit local root");
    config.score_sample_access = access;
    let mut session = Session::with_config(config).expect("session");
    session.enable_default_samples().expect("default samples");

    // Local manifest + bundled lookup inside the very same score evaluation.
    let source = r#"
          samples('local:');
          const dClip = await getDuration('clip');
          const dBd = await getDuration('bd');
          const dBdAlias = await getDur('bd:0');
          pure([dClip, dBd, dBdAlias])
        "#;
    session.evaluate(source).expect("evaluate getDuration");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query active");
    let Value::List(items) = &haps[0].value else {
        panic!("expected list, got {:?}", haps[0].value);
    };
    let d_clip = items[0].as_f64().expect("dClip number");
    let d_bd = items[1].as_f64().expect("dBd number");
    let d_bd_alias = items[2].as_f64().expect("dBdAlias number");
    assert!(
        (d_clip - 0.5).abs() < 0.005,
        "expected ~0.5s clip duration, got {d_clip}"
    );
    assert!(d_bd > 0.01 && d_bd < 10.0, "unexpected bd duration: {d_bd}");
    assert!((d_bd - d_bd_alias).abs() < 1e-6);

    // Unknown sample rejects cleanly.
    let err = session
        .evaluate("await getDuration('no_such_sample_xyz'); silence")
        .expect_err("unknown sample should error");
    assert!(
        err.to_string().contains("no_such_sample_xyz"),
        "unexpected error: {err}"
    );
}

#[test]
fn theme_and_fscope_flow_through_session_and_ui_layout() {
    let mut session = Session::new().expect("session");
    session
        .evaluate(r#"theme("paper"); s("bd")"#)
        .expect("evaluate top-level theme");
    assert_eq!(session.score_theme(), Some("paper"));

    // Replacing with a score without top-level theme clears score_theme.
    session
        .evaluate(r#"s("bd sd").theme("<night paper>")"#)
        .expect("evaluate patterned theme");
    assert_eq!(session.score_theme(), None);

    let haps_c0 = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("cycle 0");
    let haps_c1 = session
        .query(Fraction::ONE, Fraction::int(2))
        .expect("cycle 1");
    assert_eq!(haps_c0[0].ui_theme(), Some("night"));
    assert_eq!(haps_c1[0].ui_theme(), Some("paper"));

    // fscope & _fscope produce valid UiLayout visual entries.
    let layout = ui_events::visual_layout(r#"s("sawtooth")._fscope({ scale: 0.5 })"#, 1)
        .expect("fscope visual layout");
    assert!(
        layout
            .ui_layout
            .visuals
            .iter()
            .any(|visual| visual.kind == "fscope"),
        "expected fscope visual in layout: {:?}",
        layout.ui_layout.visuals
    );
}
