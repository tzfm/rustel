//! Room portability checks for shared collaboration sessions.
//!
//! A room score must only rely on sounds and helpers available on every
//! participant's machine: built-in defaults, General MIDI soundfonts, synths,
//! and remote `samples(...)` declared in the score itself. Local-only banks
//! (Settings ▸ Samples, the open set folder, `local:` specs, other scenes'
//! imports, and personal setups/prebakes) are refused by the linter and dimmed
//! in the Samples tab using this same single owner.

use crate::samples::{SampleLibrary, SoundOrigin, SoundProvenance, is_local_folder_spec};
use crate::sounds::SamplesImport;

use super::{Diagnostic, Level};

/// Whether a sound with `provenance` plays for every participant in a room
/// whose score contains `imports`.
///
/// One rule shared by both the room linter and the Studio Samples tab.
pub fn room_plays(
    name: &str,
    provenance: &SoundProvenance,
    imports: &[SamplesImport],
    library: Option<&SampleLibrary>,
) -> bool {
    match provenance.origin {
        SoundOrigin::Default | SoundOrigin::Font | SoundOrigin::Synth => true,
        // Live audio input and set-folder files exist only on this machine.
        SoundOrigin::Input | SoundOrigin::Set => false,
        SoundOrigin::Global | SoundOrigin::Score => {
            score_imports_sound(name, provenance.import.as_deref(), imports, library)
        }
    }
}

/// Whether one of `imports` in this score (excluding `local:` specs) brings `name`.
fn score_imports_sound(
    name: &str,
    provenance_import: Option<&str>,
    imports: &[SamplesImport],
    library: Option<&SampleLibrary>,
) -> bool {
    for import in imports {
        // Inline map (`samples({ kick: 'https://...' })`) naming `name` directly.
        if let Some(keys) = &import.keys
            && keys.iter().any(|key| key.eq_ignore_ascii_case(name))
        {
            return true;
        }
        let Some(spec) = import.spec.as_deref() else {
            continue;
        };
        if is_local_folder_spec(spec) {
            continue;
        }
        if provenance_import.is_some_and(|owner| owner == spec) {
            return true;
        }
        if library.is_some_and(|lib| lib.import_brought_sound(spec, name)) {
            return true;
        }
    }
    false
}

/// Whether a `.bank("…")` family has at least one sound playable by the room.
pub(super) fn bank_plays_in_room(
    bank: &str,
    imports: &[SamplesImport],
    library: &SampleLibrary,
) -> bool {
    let mut playable = false;
    library.visit_bank_entries(bank, |key, prov| {
        if !playable && (prov.shadows_default || room_plays(key, &prov, imports, Some(library))) {
            playable = true;
        }
    });
    playable
}

/// Refuse `samples('local:…')` and local filesystem folder specs in a room score.
pub(super) fn local_samples_imports<'a>(
    imports: &'a [SamplesImport],
) -> impl Iterator<Item = Diagnostic> + 'a {
    imports.iter().filter_map(|import| {
        let spec = import.spec.as_deref()?;
        is_local_folder_spec(spec).then(|| Diagnostic {
            level: Level::Value,
            message: "local: samples stay on this machine - the room cannot load them".into(),
            from: import.from,
            to: import.to,
        })
    })
}

/// Human-readable description of a local-only sound origin for diagnostics.
pub(super) fn local_origin_label(provenance: &SoundProvenance) -> &'static str {
    match provenance.origin {
        SoundOrigin::Global => "Settings ▸ Samples",
        SoundOrigin::Set => "this set's folder",
        SoundOrigin::Score => "another scene's samples()",
        SoundOrigin::Input => "local audio input",
        _ => "this machine",
    }
}

/// Diagnostic for a sound name in a room score: `None` when the room can hear
/// it, `Some((Level::Note, …))` when a local layer shadows a default the room
/// hears, or `Some((Level::Value, …))` when only this machine can play it.
pub(super) fn check_sound_in_room(
    name: &str,
    provenance: &SoundProvenance,
    imports: &[SamplesImport],
    library: &SampleLibrary,
) -> Option<(Level, String)> {
    if room_plays(name, provenance, imports, Some(library)) {
        return None;
    }
    let where_from = local_origin_label(provenance);
    if provenance.shadows_default {
        return Some((
            Level::Note,
            format!("{name} plays from {where_from} here - the room hears the default {name}"),
        ));
    }
    Some((
        Level::Value,
        format!("\"{name}\" plays only on this machine ({where_from}) - the room cannot hear it"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lint::{LintContext, lint_with};
    use crate::samples::GlobalSource;
    use rustel_transpiler::Language;

    fn write_tiny_wav(path: &std::path::Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        // Minimal 44-byte valid PCM WAV header with 0 sample bytes.
        let mut wav = Vec::with_capacity(44);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&36u32.to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&44100u32.to_le_bytes());
        wav.extend_from_slice(&88200u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&0u32.to_le_bytes());
        std::fs::write(path, wav).expect("write wav");
    }

    fn room_ctx() -> LintContext {
        LintContext {
            room: true,
            ..LintContext::default()
        }
    }

    #[test]
    fn room_lint_refuses_local_samples_settings_set_folder_and_setup_helpers() {
        let dir = tempfile::tempdir().expect("temp dir");
        let set_dir = dir.path().join("set");
        let global_dir = dir.path().join("global");
        write_tiny_wav(&set_dir.join("setkick/0.wav"));
        write_tiny_wav(&global_dir.join("mykick/0.wav"));
        write_tiny_wav(&global_dir.join("MyKit_snare/0.wav"));
        // Shadow a default sound (`bd`) inside the Settings folder.
        write_tiny_wav(&global_dir.join("bd/0.wav"));

        let library = SampleLibrary::load_default().expect("default library");
        // Wait for default manifests only if needed; `load_default` loads pinned inline banks & GM.
        library.adopt_set_folder(&set_dir).expect("set folder");
        library.adopt_global_sources_settled(&[GlobalSource {
            spec: global_dir.to_string_lossy().into_owned(),
            enabled: true,
        }]);
        // Also simulate a sound registered by another scene's score import.
        library
            .register_trusted_custom(r#"{"otherkick":["http://127.0.0.1:9/k.wav"]}"#, None)
            .expect("other scene bank");
        library.note_samples_source_brought_for_tests("github:peer/other", &["otherkick"]);

        // Verify provenance follows playback order.
        assert_eq!(
            library.provenance_of("setkick").expect("setkick").origin,
            SoundOrigin::Set
        );
        assert_eq!(
            library.provenance_of("mykick").expect("mykick").origin,
            SoundOrigin::Global
        );
        assert_eq!(
            library
                .provenance_of("otherkick")
                .expect("otherkick")
                .origin,
            SoundOrigin::Score
        );
        assert_eq!(
            library.provenance_of("sawtooth").expect("sawtooth").origin,
            SoundOrigin::Synth
        );
        assert_eq!(
            library.provenance_of("gm_piano").expect("gm_piano").origin,
            SoundOrigin::Font
        );

        let local_ctx = LintContext::default();
        let rctx = room_ctx();

        // 1. Settings-only, set-folder, and other-scene sounds pass locally, fail in room.
        for (source, expected_phrase) in [
            (r#"$: s("mykick")"#, "Settings"),
            (r#"$: s("setkick")"#, "set's folder"),
            (r#"$: s("otherkick")"#, "another scene"),
        ] {
            assert!(
                lint_with(source, Language::Strudel, Some(&library), &local_ctx)
                    .iter()
                    .all(|d| d.level == Level::Note),
                "should pass outside room: {source}"
            );
            let diags = lint_with(source, Language::Strudel, Some(&library), &rctx);
            assert!(
                diags
                    .iter()
                    .any(|d| d.level == Level::Value && d.message.contains(expected_phrase)),
                "expected refusal containing {expected_phrase:?} for {source}, got {diags:?}"
            );
        }

        // 2. When the score explicitly imports the same remote spec, its sound passes in room!
        let imported_ok = lint_with(
            r#"samples('github:peer/other'); $: s("otherkick")"#,
            Language::Strudel,
            Some(&library),
            &rctx,
        );
        assert!(
            imported_ok.iter().all(|d| d.level == Level::Note),
            "sound imported by this score should pass: {imported_ok:?}"
        );

        // 3. Unloaded remote samples('github:...') refuses no sound name (no false positives).
        let pending_remote = lint_with(
            r#"samples('github:someone/unloaded'); $: s("anything_custom")"#,
            Language::Strudel,
            Some(&library),
            &rctx,
        );
        assert!(
            pending_remote.iter().all(|d| d.level == Level::Note),
            "unloaded remote import should not refuse sound names: {pending_remote:?}"
        );

        // 4. samples('local:kit') is refused at the spec in a room.
        let local_spec = lint_with(
            r#"samples('local:kit'); $: s("sawtooth")"#,
            Language::Strudel,
            Some(&library),
            &rctx,
        );
        assert!(
            local_spec
                .iter()
                .any(|d| d.level == Level::Value && d.message.contains("local:")),
            "local: spec must be refused in room: {local_spec:?}"
        );

        // 5. Built-in synths and GM soundfonts pass in a room.
        let builtin = lint_with(
            r#"$: s("sawtooth gm_piano")"#,
            Language::Strudel,
            Some(&library),
            &rctx,
        );
        assert!(
            builtin.iter().all(|d| d.level == Level::Note),
            "synths and GM must pass in room: {builtin:?}"
        );

        // 6. A `.bank` whose family exists only in Settings is refused in a room.
        let local_bank = lint_with(
            r#"$: s("snare").bank("MyKit")"#,
            Language::Strudel,
            Some(&library),
            &rctx,
        );
        assert!(
            local_bank
                .iter()
                .any(|d| d.level == Level::Value && d.message.contains("only on this machine")),
            "Settings-only bank must be refused in room: {local_bank:?}"
        );

        // 7. A setup helper passes outside a room and is refused inside a room.
        let mut setup_ctx = LintContext {
            setup_names: vec!["myriff".into()],
            ..LintContext::default()
        };
        assert!(
            lint_with(
                r#"$: s("sawtooth").myriff()"#,
                Language::Strudel,
                None,
                &setup_ctx
            )
            .is_empty()
        );
        setup_ctx.room = true;
        let setup_diags = lint_with(
            r#"$: s("sawtooth").myriff()"#,
            Language::Strudel,
            None,
            &setup_ctx,
        );
        assert!(
            setup_diags
                .iter()
                .any(|d| d.level == Level::Value && d.message.contains("comes from your setup")),
            "setup helper must be refused in room: {setup_diags:?}"
        );

        // 8. A typo suggestion in a room never suggests a local-only sound (`mykick`).
        let typo = lint_with(r#"$: s("mykic")"#, Language::Strudel, Some(&library), &rctx);
        assert!(
            typo.iter().all(|d| !d.message.contains("mykick")),
            "room typo suggestion must never suggest local-only sound: {typo:?}"
        );

        // 9. Shadowed default (`bd` in Settings over default `bd`): Note only if default exists.
        if library.has_default_or_font("bd") {
            let shadowed = lint_with(r#"$: s("bd")"#, Language::Strudel, Some(&library), &rctx);
            assert!(
                shadowed.iter().all(|d| d.level == Level::Note),
                "shadowed default must be a Note, not a refusal: {shadowed:?}"
            );
            assert!(
                shadowed
                    .iter()
                    .any(|d| d.level == Level::Note && d.message.contains("room hears the default")),
                "expected shadowing note: {shadowed:?}"
            );
        }
    }
}
