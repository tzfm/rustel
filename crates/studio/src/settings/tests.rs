/// A letter on the vst page jumps to a plugin, and the keys the page
/// binds stay bound: `a` adds a folder from any row, and `d` takes a
/// folder off only on the rows that hold one.
#[cfg(feature = "vst")]
#[test]
fn a_letter_jumps_and_the_bound_keys_of_the_vst_page_stay() {
    let mut settings = UiSettings::default();
    let features = TerminalFeatures::default();
    let mut sheet = SettingsSheet::default();
    sheet.show_page(SettingsPage::Vst);
    sheet.vst_folder_count = 1;
    sheet.vst_standard_count = 1;
    sheet.vst_preset_folder_count = 1;
    sheet.vst_scanned_count = 3;
    let mut key = |sheet: &mut SettingsSheet, code| sheet.key(code, &mut settings, &features);
    // The rows before the plugins: the folder the player added, then
    // the standard folder, then the preset folder.
    sheet.selected = VST_CONTROL_COUNT;
    assert_eq!(
        key(&mut sheet, KeyCode::Char('d')),
        SettingsAction::RemoveVstFolder(0)
    );
    // `a` keeps its add from every row, and a letter no row binds
    // jumps to the plugins.
    assert_eq!(
        key(&mut sheet, KeyCode::Char('a')),
        SettingsAction::AddVstFolder
    );
    assert_eq!(
        key(&mut sheet, KeyCode::Char('s')),
        SettingsAction::JumpVst('s')
    );
    assert_eq!(
        key(&mut sheet, KeyCode::Char('S')),
        SettingsAction::JumpVst('S')
    );
    // On a plugin row no folder sits under, `d` is a letter too.
    sheet.selected = VST_CONTROL_COUNT + 3 + 1;
    assert_eq!(
        key(&mut sheet, KeyCode::Char('d')),
        SettingsAction::JumpVst('d')
    );
}

/// `/` filters the plugin list by its letters, and while the letters
/// build the filter every key the page binds is a letter of it: `a`
/// adds no folder, `d` removes none, and Space switches no plugin.
/// Enter keeps the filter standing, and Esc - which the sheet owes
/// back once the filter is gone - drops it whole.
#[cfg(feature = "vst")]
#[test]
fn a_slash_filters_the_plugins_and_the_bound_keys_type() {
    let mut settings = UiSettings::default();
    let features = TerminalFeatures::default();
    let mut sheet = SettingsSheet::default();
    sheet.show_page(SettingsPage::Vst);
    sheet.vst_folder_count = 1;
    sheet.vst_standard_count = 1;
    sheet.vst_preset_folder_count = 1;
    sheet.vst_scanned_count = 3;
    sheet.vst_shown = 3;
    // The App owns the text and mirrors its state into the sheet;
    // this is its half, run beside the sheet's.
    let mut filter = VstFilter::default();
    let mut key = |sheet: &mut SettingsSheet, code| {
        let action = sheet.key(code, &mut settings, &features);
        filter = std::mem::take(&mut filter).typed(code);
        sheet.vst_filter = match &filter {
            VstFilter::Off => VstFilterState::Off,
            VstFilter::Typing(_) => VstFilterState::Typing,
            VstFilter::Set(_) => VstFilterState::Set,
        };
        action
    };
    assert_eq!(
        key(&mut sheet, KeyCode::Char('/')),
        SettingsAction::FilterVst(KeyCode::Char('/'))
    );
    for letter in ['a', 'd', ' ', 's'] {
        assert_eq!(
            key(&mut sheet, KeyCode::Char(letter)),
            SettingsAction::FilterVst(KeyCode::Char(letter)),
            "{letter} is a letter of the filter"
        );
    }
    assert_eq!(sheet.vst_filter, VstFilterState::Typing);
    // Enter keeps the filter standing, and the letters jump again.
    assert_eq!(
        key(&mut sheet, KeyCode::Enter),
        SettingsAction::FilterVst(KeyCode::Enter)
    );
    assert_eq!(sheet.vst_filter, VstFilterState::Set);
    assert_eq!(
        key(&mut sheet, KeyCode::Char('s')),
        SettingsAction::JumpVst('s')
    );
    // `/` takes the standing filter back up, and Esc drops it whole;
    // once it is gone, Esc owes the sheet back its close.
    assert_eq!(
        key(&mut sheet, KeyCode::Char('/')),
        SettingsAction::FilterVst(KeyCode::Char('/'))
    );
    assert_eq!(sheet.vst_filter, VstFilterState::Typing);
    assert_eq!(
        key(&mut sheet, KeyCode::Esc),
        SettingsAction::FilterVst(KeyCode::Esc)
    );
    assert_eq!(sheet.vst_filter, VstFilterState::Off);
    assert_eq!(key(&mut sheet, KeyCode::Esc), SettingsAction::Close);
}

/// While a filter stands, the cursor walks the plugins it kept and no
/// others, and the rows the keys address are places among the kept.
#[cfg(feature = "vst")]
#[test]
fn a_standing_filter_walks_the_plugins_it_kept() {
    let mut settings = UiSettings::default();
    let features = TerminalFeatures::default();
    let mut sheet = SettingsSheet::default();
    sheet.show_page(SettingsPage::Vst);
    sheet.vst_folder_count = 1;
    sheet.vst_standard_count = 1;
    sheet.vst_preset_folder_count = 1;
    sheet.vst_scanned_count = 3;
    // The filter kept one of the three.
    sheet.vst_filter = VstFilterState::Set;
    sheet.vst_shown = 1;
    let mut key = |sheet: &mut SettingsSheet, code| sheet.key(code, &mut settings, &features);
    // The one row that shows is the last of the page: Down wraps to
    // the first, and not into the plugins the filter dropped.
    sheet.selected = VST_CONTROL_COUNT + 3;
    assert_eq!(
        key(&mut sheet, KeyCode::Down),
        SettingsAction::Nothing,
        "Down stays on the page"
    );
    assert_eq!(sheet.selected, 0, "Down wraps within the rows that show");
    // Enter and Space address the kept row's place, for the App to
    // find the plugin it holds.
    sheet.selected = VST_CONTROL_COUNT + 3;
    assert_eq!(
        key(&mut sheet, KeyCode::Enter),
        SettingsAction::ToggleVstPresets(0)
    );
    assert_eq!(
        key(&mut sheet, KeyCode::Char(' ')),
        SettingsAction::ToggleAudioThread(0)
    );
}

#[test]
fn advanced_piano_controls_select_sound_and_bound_volume() {
    let mut settings = UiSettings::default();
    let features = TerminalFeatures::default();
    let mut sheet = SettingsSheet {
        selected: ROWS
            .iter()
            .position(|row| matches!(row, Row::PianoSound))
            .unwrap(),
        ..SettingsSheet::default()
    };
    assert_eq!(settings.piano_sound, super::super::PianoSound::Triangle);
    assert_eq!(settings.piano_volume, 130);
    sheet.key(KeyCode::Right, &mut settings, &features);
    assert_eq!(settings.piano_sound, super::super::PianoSound::Square);
    sheet.key(KeyCode::Left, &mut settings, &features);
    assert_eq!(settings.piano_sound, super::super::PianoSound::Triangle);
    sheet.key(KeyCode::Down, &mut settings, &features);
    sheet.key(KeyCode::Right, &mut settings, &features);
    assert_eq!(settings.piano_volume, 140);
    for _ in 0..25 {
        sheet.key(KeyCode::Right, &mut settings, &features);
    }
    assert_eq!(settings.piano_volume, 200);
    for _ in 0..25 {
        sheet.key(KeyCode::Left, &mut settings, &features);
    }
    assert_eq!(settings.piano_volume, 0);
}

#[test]
fn advanced_polyphony_steps_clamp_and_explain_the_cpu_tradeoff() {
    let mut settings = UiSettings::default();
    let features = TerminalFeatures::default();
    let mut sheet = SettingsSheet {
        selected: ROWS
            .iter()
            .position(|row| matches!(row, Row::MaxPolyphony))
            .unwrap(),
        ..SettingsSheet::default()
    };
    assert_eq!(settings.max_polyphony, 128);
    for expected in [192, 256, 256] {
        sheet.key(KeyCode::Right, &mut settings, &features);
        assert_eq!(settings.max_polyphony, expected);
    }
    for expected in [192, 128, 64, 32, 32] {
        sheet.key(KeyCode::Left, &mut settings, &features);
        assert_eq!(settings.max_polyphony, expected);
    }
    assert_eq!(step_max_polyphony(96, false), 64);
    assert_eq!(step_max_polyphony(96, true), 128);
    assert_eq!(max_polyphony_readout(128, None), "128 (default)");
    assert_eq!(max_polyphony_readout(256, None), "256");
    assert_eq!(max_polyphony_readout(256, Some(4)), "256 (score 4)");
    assert_eq!(max_polyphony_readout(128, Some(128)), "128 (score 128)");
    for width in [60, 80, 120] {
        let buffer = render_sheet(sheet, &settings, &features, Rect::new(0, 0, width, 24));
        let text = buffer
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(text.contains("max polyphony"), "{text}");
        assert!(text.contains("CPU") && text.contains("crackles"), "{text}");
    }
}

/// A kept rung reads back as the rung, so the arrows find it on the
/// ladder after a restart; an off-ladder size is kept exactly; a size
/// the engine would refuse falls back to Automatic.
#[test]
fn output_latency_round_trips_through_its_key() {
    for rung in OutputLatency::LADDER {
        assert_eq!(OutputLatency::parse(&rung.key()), rung, "{rung:?}");
        assert_eq!(rung.step(true).step(false), rung, "{rung:?}");
    }
    assert_eq!(
        OutputLatency::parse("128").step(true),
        OutputLatency::Frames256
    );
    assert_eq!(OutputLatency::parse("96"), OutputLatency::Frames(96));
    assert_eq!(OutputLatency::parse("96").key(), "96");
    assert_eq!(OutputLatency::parse(" 512 "), OutputLatency::Frames512);
    assert_eq!(OutputLatency::parse("0"), OutputLatency::Automatic);
    assert_eq!(OutputLatency::parse("16"), OutputLatency::Automatic);
    assert_eq!(OutputLatency::parse("65536"), OutputLatency::Automatic);
    assert_eq!(OutputLatency::parse("auto"), OutputLatency::Automatic);
    assert_eq!(OutputLatency::parse("nonsense"), OutputLatency::Automatic);
    assert_eq!(OutputLatency::from_frames(2048), OutputLatency::Frames2048);
    assert_eq!(OutputLatency::parse("31"), OutputLatency::Automatic);
    assert_eq!(OutputLatency::parse("16385"), OutputLatency::Automatic);
    assert_eq!(OutputLatency::parse("16384"), OutputLatency::Frames(16_384));
}

/// An off-ladder size - from `--buffer-frames` or the preferences file -
/// steps to the nearest rung in the direction asked, not to the
/// ladder's start.
#[test]
fn an_off_ladder_output_latency_steps_to_the_nearest_rung() {
    assert_eq!(
        OutputLatency::Frames(96).step(true),
        OutputLatency::Frames128
    );
    assert_eq!(
        OutputLatency::Frames(96).step(false),
        OutputLatency::Frames64
    );
    assert_eq!(
        OutputLatency::Frames(4096).step(false),
        OutputLatency::Frames2048
    );
    assert_eq!(
        OutputLatency::Frames(4096).step(true),
        OutputLatency::Automatic,
        "past the top rung the ladder wraps, as the rungs do"
    );
}

/// On Windows the callback stays at the WASAPI period and a larger
/// size chosen is queued ahead of it: the row reads the buffer the
/// host grants, not the period. A host that really gives a different
/// size still says so, and a closed stream reads the choice alone.
#[test]
fn the_output_latency_row_reads_the_buffer_the_host_grants() {
    let facts = |requested: u32, reported: Option<u32>, period: Option<u32>| {
        rustel_audio::AudioOutputFacts::new(
            rustel_audio::AudioHost::cpal("host"),
            "device",
            48_000,
            2,
            Some(rustel_audio::AudioSampleFormat::F32),
            requested,
            reported,
        )
        .with_device_period_frames(period)
    };
    let wasapi = facts(2048, Some(480), Some(480));
    assert_eq!(
        output_latency_readout(OutputLatency::Frames2048, Some(&wasapi)),
        "2048 frames \u{b7} 42.7 ms"
    );
    let clamped = facts(2048, Some(1024), None);
    assert_eq!(
        output_latency_readout(OutputLatency::Frames2048, Some(&clamped)),
        "2048 asked, 1024 given \u{b7} 21.3 ms"
    );
    let automatic = facts(480, Some(480), Some(480));
    assert_eq!(
        output_latency_readout(OutputLatency::Automatic, Some(&automatic)),
        "automatic \u{b7} 480 frames \u{b7} 10.0 ms"
    );
    assert_eq!(
        output_latency_readout(OutputLatency::Frames256, None),
        "256 frames"
    );
    assert_eq!(
        output_latency_readout(OutputLatency::Automatic, None),
        "automatic"
    );
}

use super::*;
use crossterm::event::KeyCode;

/// The biggest-sound ceiling is the player's, within a guard that is
/// not: a rung may not remove the thing that stops `/dev/zero`.
#[test]
fn the_sample_ceiling_is_the_players_between_two_walls() {
    // The ladder only climbs, and every rung is a real ceiling the
    // audio crate will accept.
    let mut seen = 0usize;
    for rung in SampleCeiling::LADDER {
        assert!(rung.bytes() > seen, "the ladder climbs: {}", rung.label());
        seen = rung.bytes();
        assert_eq!(
            rustel_audio::set_sample_pcm_ceiling(rung.bytes()),
            rung.bytes(),
            "{} is inside the guard",
            rung.label()
        );
        assert_eq!(SampleCeiling::parse(rung.key()), rung, "it survives prefs");
    }
    assert_eq!(
        SampleCeiling::default().bytes(),
        rustel_audio::DEFAULT_SAMPLE_PCM_BYTES
    );
    assert_eq!(
        seen,
        rustel_audio::MAX_SAMPLE_PCM_BYTES,
        "the top rung is the wall"
    );

    // Neither wall can be argued with, however the ask arrives.
    assert_eq!(
        rustel_audio::set_sample_pcm_ceiling(usize::MAX),
        rustel_audio::MAX_SAMPLE_PCM_BYTES
    );
    assert_eq!(
        rustel_audio::set_sample_pcm_ceiling(0),
        rustel_audio::MIN_SAMPLE_PCM_BYTES
    );

    // A four-and-a-half-minute stereo take fits the default ceiling and
    // does not fit the tight one.
    let take = 112_805_430;
    assert!(take < SampleCeiling::default().bytes());
    assert!(take > SampleCeiling::Tight.bytes(), "and 64 MiB refused it");
    // 48 kHz float stereo is 384 kB a second, so the default holds
    // about eleven and a half minutes of it.
    assert!(
        (11.0..12.0).contains(&SampleCeiling::default().minutes()),
        "{}",
        SampleCeiling::default().minutes()
    );

    // Put it back, so a later test in this process is not left with
    // whatever this one wanted.
    rustel_audio::set_sample_pcm_ceiling(rustel_audio::DEFAULT_SAMPLE_PCM_BYTES);
}

/// The biggest-video ceiling climbs inside the runtime's guard, and
/// a rung survives prefs.
#[test]
fn the_video_ceiling_climbs_to_the_guard_and_survives_prefs() {
    let mut seen = 0usize;
    for rung in VideoCeiling::LADDER {
        assert!(rung.bytes() > seen, "the ladder climbs: {}", rung.label());
        seen = rung.bytes();
        assert_eq!(VideoCeiling::parse(rung.key()), rung, "it survives prefs");
    }
    assert_eq!(
        seen,
        rustel_runtime::MAX_VIDEO_FILE_BYTES,
        "the top rung is the guard"
    );
    assert_eq!(
        VideoCeiling::default().bytes(),
        rustel_runtime::DEFAULT_VIDEO_FILE_BYTES
    );
    assert_eq!(VideoCeiling::Standard.step(true), VideoCeiling::Large);
    assert_eq!(VideoCeiling::Small.step(false), VideoCeiling::Vast);
}

/// The sheet is one height for every page of controls, and more than
/// one test wants a terminal tall enough to draw all of it.
fn tallest_page() -> u16 {
    [ROWS, APPEARANCE_ROWS]
        .into_iter()
        .map(|rows| grouped_rows(rows).len() as u16)
        .max()
        .unwrap_or(0)
}

/// The sheet shows the selected row's explanation once: on the row when
/// it fits, in a block underneath when it does not. One rule row closes
/// a group and opens the next.
#[test]
fn the_sheet_is_no_taller_than_what_it_has_to_say() {
    let settings = UiSettings::default();
    let features = TerminalFeatures::default();
    let controls = tallest_page();

    // Wide enough for the longest explanation to sit on its own row, and tall
    // enough that the 70% height cap does not clip the full sheet.
    let wide = Rect::new(0, 0, 190, (controls + 10) * 2);
    assert_eq!(SettingsSheetView::explain_rows(wide), 0);
    let (sheet, _) = SettingsSheetView::geometry(wide).expect("a sheet");
    assert_eq!(sheet.height, controls + 3, "border, hints, border");
    let appearance = SettingsSheet {
        page: SettingsPage::Appearance,
        ..SettingsSheet::default()
    };
    let text = sheet_text(appearance, &settings, &features, wide);
    assert!(
        text.contains("┌─ Look ─"),
        "the first group opens with its own row: {text}"
    );
    assert!(
        text.contains("├─ Editor ─"),
        "one rule closes a group and opens the next: {text}"
    );
    assert!(
        !text.contains("└─") || text.matches("└─").count() == 1,
        "and only the last group closes with its own row"
    );
    let explanation = APPEARANCE_ROWS[0].explain();
    assert_eq!(
        text.matches(explanation).count(),
        1,
        "said once, on the row it belongs to"
    );

    // Narrow enough that the row trims the explanation. The block
    // underneath then takes only the rows the wrap needs.
    let narrow = Rect::new(0, 0, 64, (controls + 10) * 2);
    let reserved = SettingsSheetView::explain_rows(narrow);
    assert!((1..=5).contains(&reserved), "{reserved}");
    let (sheet, _) = SettingsSheetView::geometry(narrow).expect("a sheet");
    assert_eq!(sheet.height, controls + 3 + reserved);
    let text = sheet_text(appearance, &settings, &features, narrow);
    assert!(
        text.contains(explanation),
        "the block says in full what the row had to trim: {text}"
    );

    // On a regular terminal, the sheet caps at 70% height so the top 30% of
    // the score stays visible above it.
    let typical = Rect::new(0, 0, 120, 40);
    let (capped, _) = SettingsSheetView::geometry(typical).expect("a capped sheet");
    assert_eq!(capped.height, 28, "30% less than full height");
    assert_eq!(capped.y, 12, "top 30% stays clear for the score");
}

fn buffer_lines(buffer: &Buffer, area: Rect) -> Vec<String> {
    (0..area.height)
        .map(|y| {
            (area.x..area.right())
                .map(|x| buffer.cell((x, y)).unwrap().symbol().to_owned())
                .collect::<String>()
        })
        .collect()
}

fn sheet_text(
    sheet: SettingsSheet,
    settings: &UiSettings,
    features: &TerminalFeatures,
    area: Rect,
) -> String {
    let buffer = render_sheet(sheet, settings, features, area);
    buffer_lines(&buffer, area).join("\n")
}

fn render_sheet(
    sheet: SettingsSheet,
    settings: &UiSettings,
    features: &TerminalFeatures,
    area: Rect,
) -> Buffer {
    render_sheet_for_set(sheet, settings, features, area, None)
}

fn render_sheet_for_set(
    sheet: SettingsSheet,
    settings: &UiSettings,
    features: &TerminalFeatures,
    area: Rect,
    set_limiter: Option<String>,
) -> Buffer {
    let theme = Theme::default();
    let mut buffer = Buffer::empty(area);
    SettingsSheetView {
        set_limiter,
        ..SettingsSheetView::test_default(sheet, settings, features, &theme)
    }
    .render(area, &mut buffer);
    buffer
}

#[test]
fn terminal_profile_selection_cycles_known_profiles_and_automatic() {
    let profiles: Vec<_> = super::super::terminal::conflicts::known().collect();
    assert!(!profiles.is_empty());
    let mut settings = UiSettings::default();
    let mut sheet = SettingsSheet {
        page: SettingsPage::Keybinds,
        selected: TERMINAL_PROFILE_ROW,
        keybind_count: RESET_KEYBINDS_ROW + 1,
        ..SettingsSheet::default()
    };
    let features = TerminalFeatures {
        name: "detected terminal".into(),
        ..Default::default()
    };
    assert!(settings.terminal_profile.is_none());
    assert_eq!(
        terminal_profile_label(&settings, &features),
        "automatic (detected terminal)"
    );
    for name in &profiles {
        assert_eq!(
            sheet.key(KeyCode::Right, &mut settings, &features),
            SettingsAction::Changed
        );
        assert_eq!(settings.terminal_profile.as_deref(), Some(*name));
    }
    assert_eq!(
        sheet.key(KeyCode::Enter, &mut settings, &features),
        SettingsAction::Changed
    );
    assert!(settings.terminal_profile.is_none());
    sheet.key(KeyCode::Left, &mut settings, &features);
    assert_eq!(
        settings.terminal_profile.as_deref(),
        profiles.last().copied()
    );
    assert_eq!(
        features.name, "detected terminal",
        "a profile cannot change measured capabilities"
    );
    assert_eq!(
        step_terminal_profile(Some(&profiles[0].to_uppercase()), false),
        None
    );
}

/// A profile pinned over another detected emulator names both on the
/// row. The reset prompts keep the profile name alone.
#[test]
fn a_profile_pinned_over_another_terminal_names_both_on_the_row() {
    let features = TerminalFeatures {
        name: "kitty 0.35.2".into(),
        ..Default::default()
    };
    let mut settings = UiSettings {
        terminal_profile: Some("Windows Terminal".into()),
        ..Default::default()
    };
    assert_eq!(
        terminal_row_label(&settings, &features),
        "Windows Terminal (this terminal: kitty 0.35.2)"
    );
    assert_eq!(
        terminal_profile_label(&settings, &features),
        "Windows Terminal"
    );
    settings.terminal_profile = Some("kitty".into());
    assert_eq!(terminal_row_label(&settings, &features), "kitty");
    settings.terminal_profile = None;
    assert_eq!(
        terminal_row_label(&settings, &features),
        "automatic (kitty 0.35.2)"
    );
}

#[test]
fn a_long_detected_terminal_and_its_controls_wrap_below_the_keybind_list() {
    let features = TerminalFeatures {
        name: "tmux 3.5 via screen via Windows Terminal 1.20".into(),
        ..Default::default()
    };
    let settings = UiSettings::default();
    let sheet = SettingsSheet {
        page: SettingsPage::Keybinds,
        keybind_count: RESET_KEYBINDS_ROW + 1,
        ..Default::default()
    };
    let frame = Rect::new(0, 0, 60, 24);
    let (panel, rows) = sheet.geometry_for(frame).unwrap();
    let buffer = render_sheet(sheet, &settings, &features, frame);
    let footer = (rows.bottom()..panel.bottom().saturating_sub(1))
        .map(|y| {
            (rows.x..rows.right())
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join(" ");
    let footer = footer.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        footer.contains(&terminal_profile_label(&settings, &features)),
        "{footer}"
    );
    assert!(footer.contains("Left/Right: choose"), "{footer}");
    assert!(footer.contains("Del: automatic"), "{footer}");
}

#[test]
fn profile_reset_and_binding_relearn_have_separate_row_actions() {
    let features = TerminalFeatures::default();
    let mut settings = UiSettings {
        terminal_profile: Some("kitty".into()),
        ..Default::default()
    };
    let mut sheet = SettingsSheet {
        page: SettingsPage::Keybinds,
        keybind_count: RESET_KEYBINDS_ROW + 1,
        ..Default::default()
    };
    assert_eq!(
        sheet.key(KeyCode::Delete, &mut settings, &features),
        SettingsAction::Changed
    );
    assert!(settings.terminal_profile.is_none());
    assert_eq!(
        sheet.key(KeyCode::Delete, &mut settings, &features),
        SettingsAction::Nothing
    );
    sheet.select(KEYBIND_ACTION_START);
    assert_eq!(
        sheet.key(KeyCode::Enter, &mut settings, &features),
        SettingsAction::LearnKeybind(BindAction::ALL[0])
    );
    sheet.select(KEYBIND_ACTION_START + BindAction::ALL.len() - 1);
    assert_eq!(
        sheet.key(KeyCode::Delete, &mut settings, &features),
        SettingsAction::ClearKeybind(*BindAction::ALL.last().unwrap())
    );
}

#[test]
fn leaving_reset_keybinds_cancels_confirmation_by_key_click_or_page() {
    let armed = SettingsSheet {
        page: SettingsPage::Keybinds,
        selected: RESET_KEYBINDS_ROW,
        keybind_count: RESET_KEYBINDS_ROW + 1,
        confirm_reset_keybinds: true,
        ..SettingsSheet::default()
    };
    let mut settings = UiSettings::default();
    let features = TerminalFeatures::default();
    for key in [KeyCode::Up, KeyCode::Down, KeyCode::Tab, KeyCode::BackTab] {
        let mut sheet = armed;
        sheet.key(key, &mut settings, &features);
        assert!(!sheet.confirm_reset_keybinds, "{key:?}");
    }
    let mut sheet = armed;
    sheet.select(0);
    assert!(!sheet.confirm_reset_keybinds);
    let mut sheet = armed;
    sheet.show_page(SettingsPage::Mapping);
    assert!(!sheet.confirm_reset_keybinds);
}

#[test]
fn keybind_pages_follow_the_visible_height_and_clamp_at_each_end() {
    let mut settings = UiSettings::default();
    let features = TerminalFeatures::default();
    for (width, height) in [(60, 14), (100, 18), (100, 35)] {
        let area = Rect::new(0, 0, width, height);
        let mut sheet = SettingsSheet {
            page: SettingsPage::Keybinds,
            keybind_count: RESET_KEYBINDS_ROW + 1,
            ..Default::default()
        };
        let (_, rows) = sheet.geometry_for(area).unwrap();
        let shown = usize::from(rows.height);
        assert_eq!(sheet.keybind_row_at(area, rows.x, rows.y), Some(0));
        assert_eq!(sheet.keybind_row_at(area, rows.x, rows.y + 1), Some(1));
        assert_eq!(sheet.keybind_row_at(area, rows.x, rows.y + 2), None);
        assert_eq!(sheet.keybind_row_at(area, rows.x, rows.y + 3), Some(2));
        assert_eq!(
            sheet.key_in_frame(KeyCode::PageDown, &mut settings, &features, area),
            SettingsAction::Nothing
        );
        assert_eq!(sheet.selected, shown - 1);
        assert!(
            (rows.y..rows.bottom())
                .any(|y| sheet.keybind_row_at(area, rows.x, y) == Some(sheet.selected))
        );
        sheet.key_in_frame(KeyCode::PageUp, &mut settings, &features, area);
        assert_eq!(sheet.selected, 0);
        sheet.key_in_frame(KeyCode::PageUp, &mut settings, &features, area);
        assert_eq!(sheet.selected, 0, "PageUp cannot wrap to the bottom");
        sheet.key_in_frame(KeyCode::End, &mut settings, &features, area);
        assert_eq!(sheet.selected, RESET_KEYBINDS_ROW);
        assert!(
            (rows.y..rows.bottom())
                .any(|y| sheet.keybind_row_at(area, rows.x, y) == Some(RESET_KEYBINDS_ROW))
        );
        sheet.confirm_reset_keybinds = true;
        sheet.hold_scroll = true;
        sheet.key_in_frame(KeyCode::PageDown, &mut settings, &features, area);
        assert_eq!(sheet.selected, RESET_KEYBINDS_ROW);
        assert!(
            !sheet.confirm_reset_keybinds,
            "a page key cancels a pending reset even at the boundary"
        );
        assert!(!sheet.hold_scroll);
        sheet.key_in_frame(KeyCode::Home, &mut settings, &features, area);
        assert_eq!((sheet.selected, sheet.first), (0, 0));
    }
}

#[test]
fn grouped_settings_pages_measure_display_lines_and_skip_headers() {
    let area = Rect::new(0, 0, 100, 18);
    let mut settings = UiSettings::default();
    let features = TerminalFeatures::default();
    for page in [SettingsPage::Settings, SettingsPage::Appearance] {
        let mut sheet = SettingsSheet {
            page,
            ..Default::default()
        };
        let (_, rows) = sheet.geometry_for(area).unwrap();
        let shown = usize::from(rows.height);
        let display = grouped_rows(sheet.rows());
        let first_control = display
            .iter()
            .position(|row| *row == DisplayRow::Control(0))
            .unwrap();
        sheet.key_in_frame(KeyCode::PageDown, &mut settings, &features, area);
        let selected_line = display
            .iter()
            .position(|row| *row == DisplayRow::Control(sheet.selected))
            .unwrap();
        assert!(selected_line >= first_control + shown, "{page:?}");
        assert!(
            display[first_control + shown..selected_line]
                .iter()
                .all(|row| !matches!(row, DisplayRow::Control(_)))
        );
        assert!((sheet.first..sheet.first + shown).contains(&selected_line));
        sheet.key_in_frame(KeyCode::End, &mut settings, &features, area);
        assert_eq!(sheet.selected, sheet.rows().len() - 1);
        sheet.key_in_frame(KeyCode::Home, &mut settings, &features, area);
        assert_eq!(sheet.selected, 0);
    }
    assert_eq!(
        settings,
        UiSettings::default(),
        "navigation must not change a setting"
    );
}

#[test]
fn source_pages_cross_group_headings_without_losing_selection() {
    let area = Rect::new(0, 0, 100, 18);
    let mut settings = UiSettings::default();
    let features = TerminalFeatures::default();
    let mut sheet = SettingsSheet {
        page: SettingsPage::Sources,
        source_count: 4,
        default_count: 30,
        confirm_clear_cache: true,
        ..Default::default()
    };
    let shown = usize::from(sheet.geometry_for(area).unwrap().1.height);
    sheet.key_in_frame(KeyCode::PageDown, &mut settings, &features, area);
    assert!(!sheet.confirm_clear_cache);
    let lines = source_lines(sheet.source_count, sheet.default_count);
    let selected_line = lines.iter().position(|row| matches!(row, SourceLine::Row(index) | SourceLine::Control(index) if *index == sheet.selected)).unwrap();
    assert!(selected_line >= shown);
    assert!((sheet.first..sheet.first + shown).contains(&selected_line));
    sheet.key_in_frame(KeyCode::End, &mut settings, &features, area);
    assert_eq!(sheet.selected, SOURCE_CONTROL_COUNT + 4 + 30 - 1);
    sheet.key_in_frame(KeyCode::Home, &mut settings, &features, area);
    assert_eq!(sheet.selected, 0);
    sheet.source_count = 0;
    sheet.default_count = 0;
    sheet.key_in_frame(KeyCode::End, &mut settings, &features, area);
    assert_eq!(sheet.selected, SOURCE_CONTROL_COUNT - 1);
}

#[test]
fn mapping_pages_scroll_boxes_and_mouse_hits_the_visible_slots() {
    let area = Rect::new(0, 0, 100, 18);
    let mut settings = UiSettings::default();
    let features = TerminalFeatures::default();
    let mut sheet = SettingsSheet {
        page: SettingsPage::Mapping,
        ..Default::default()
    };
    let (_, rows) = sheet.geometry_for(area).unwrap();
    assert!(
        usize::from(rows.height)
            < MAPPING_SLOTS / usize::from(MAPPING_COLUMNS) * usize::from(SLOT_HEIGHT)
    );
    sheet.key_in_frame(KeyCode::End, &mut settings, &features, area);
    let grid = SlotGrid::scrolled(rows, sheet.mapping_first(rows)).unwrap();
    let cell = grid
        .cell(MAPPING_SLOTS - 1)
        .expect("the last mapping becomes visible");
    assert_eq!(sheet.slot_at(area, cell.x, cell.y), Some(MAPPING_SLOTS - 1));
    assert!(sheet.first > 0);
    sheet.key_in_frame(KeyCode::PageUp, &mut settings, &features, area);
    assert!(sheet.selected < MAPPING_SLOTS - 1);
    sheet.key_in_frame(KeyCode::Home, &mut settings, &features, area);
    assert_eq!(sheet.first, 0);
    assert_eq!(sheet.selected, 0);
}

#[test]
fn about_pages_reveal_the_report_tail_and_return_to_terminal_details() {
    let area = Rect::new(0, 0, 100, 18);
    let mut settings = UiSettings::default();
    let features = TerminalFeatures::default();
    let mut sheet = SettingsSheet {
        page: SettingsPage::About,
        ..Default::default()
    };
    let text = |sheet| {
        render_sheet(sheet, &settings, &features, area)
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>()
    };
    assert!(text(sheet).contains("Terminal:"));
    sheet.key_in_frame(KeyCode::End, &mut UiSettings::default(), &features, area);
    assert!(
        text(sheet).contains("callback"),
        "the last report line was previously unreachable"
    );
    assert!(!text(sheet).contains("Terminal:"));
    let at_end = sheet.first;
    sheet.key_in_frame(
        KeyCode::PageDown,
        &mut UiSettings::default(),
        &features,
        area,
    );
    assert_eq!(sheet.first, at_end);
    sheet.key_in_frame(KeyCode::PageUp, &mut UiSettings::default(), &features, area);
    assert!(sheet.first < at_end);
    sheet.key_in_frame(KeyCode::Home, &mut UiSettings::default(), &features, area);
    assert!(text(sheet).contains("Terminal:"));
    sheet.key_in_frame(KeyCode::Down, &mut UiSettings::default(), &features, area);
    assert_eq!(sheet.first, 1);
    sheet.key_in_frame(KeyCode::Tab, &mut settings, &features, area);
    assert_eq!(sheet.first, 0, "changing tabs resets the About scroll");
}

#[test]
fn keybind_columns_align_long_labels_and_alternate_chords() {
    let bindings = vec![
        KeybindRow {
            action: "Terminal",
            chord: "automatic".into(),
            ..Default::default()
        },
        KeybindRow {
            action: "Editor keybindings",
            chord: "Default".into(),
            ..Default::default()
        },
        KeybindRow {
            action: "Evaluate",
            chord: "^Enter".into(),
            also: "F5".into(),
            ..Default::default()
        },
        KeybindRow {
            action: "An action label longer than its entire column",
            chord: "Shift+F5".into(),
            learnt: true,
            ..Default::default()
        },
        KeybindRow {
            action: "Show sample file",
            chord: "Alt+O".into(),
            ..Default::default()
        },
        KeybindRow {
            action: "Bank alias",
            chord: "Alt+R".into(),
            ..Default::default()
        },
        KeybindRow {
            action: "Trim sample silence",
            chord: "Alt+T".into(),
            ..Default::default()
        },
    ];
    for width in [35, 70, 100] {
        let area = Rect::new(3, 2, width, bindings.len() as u16 + 1);
        let mut buffer = Buffer::empty(area);
        render_keybind_rows(&bindings, 0, 0, area, &Theme::default(), &mut buffer);
        let lines: Vec<String> = (area.y..area.bottom())
            .map(|y| {
                (area.x..area.right())
                    .map(|x| buffer[(x, y)].symbol())
                    .collect()
            })
            .collect();
        assert!(lines[KEYBIND_ACTION_START].trim().is_empty());
        let lines: Vec<_> = lines
            .into_iter()
            .filter(|line| !line.trim().is_empty())
            .collect();
        let evaluate = &lines[KEYBIND_ACTION_START];
        let overridden = &lines[KEYBIND_ACTION_START + 1];
        let chord = evaluate[..evaluate.find("^Enter").unwrap()].width();
        for (line, row) in lines.iter().zip(&bindings).skip(KEYBIND_ACTION_START) {
            assert_eq!(
                line[..line.find(&row.chord).unwrap()].width(),
                chord,
                "{line}"
            );
        }
        if width >= 70 {
            assert_eq!(
                evaluate[..evaluate.find("default").unwrap()].width(),
                overridden[..overridden.find("overridden").unwrap()].width()
            );
            assert!(evaluate.contains("also F5"));
        }
    }
}

/// The first page asks one question about the limiter; the rest is on
/// Advanced.
///
/// "Do I want a limiter" is the whole of it most of the time, and it
/// used to share the page with a ceiling and a makeup switch that
/// meant nothing until it was answered. What a limiter added from
/// here sounds like is a thing you set once.
#[test]
fn the_first_page_asks_one_thing_about_the_limiter() {
    assert!(ROWS.contains(&Row::MasterLimiter));
    // The switch leads the page; the character rows it means nothing
    // until answered follow at its end.
    let switch = ROWS
        .iter()
        .position(|row| *row == Row::MasterLimiter)
        .unwrap();
    for row in [
        Row::MasterLimiterCharacter,
        Row::MasterLimiterCeiling,
        Row::MasterLimiterMakeup,
    ] {
        let at = ROWS.iter().position(|item| *item == row).unwrap();
        assert!(at > switch, "{row:?} follows the switch");
    }

    let features = TerminalFeatures::default();
    let area = Rect::new(0, 0, 120, 64);
    let text = |settings: &UiSettings, set: Option<&str>| {
        render_sheet_for_set(
            SettingsSheet::default(),
            settings,
            &features,
            area,
            set.map(str::to_owned),
        )
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>()
    };

    let settings = UiSettings {
        master_limiter_ceiling_db: -6.0,
        ..UiSettings::default()
    };
    let off = text(&settings, None);
    assert!(off.contains("master limiter"), "the switch is on page one");
    assert!(
        off.contains("load mode"),
        "and the machine rows follow at the page's end: {off}"
    );

    // The switch is the studio's default, so the row also shows what
    // the open set uses. Each set answer fits the value column.
    for (set, expected) in [
        ("warm", "\u{25cb} off \u{b7} set warm"),
        ("punch byp", "\u{25cb} off \u{b7} set punch byp"),
        ("none", "\u{25cb} off \u{b7} set none"),
        ("unreadable", "\u{25cb} off \u{b7} set unreadable"),
    ] {
        let overruled = text(&settings, Some(set));
        assert!(
            overruled.contains(expected),
            "{set:?} came out as something else: {overruled}"
        );
    }
}

#[test]
fn grouped_controls_draw_labels_and_skip_borders_when_scrolled() {
    let settings = UiSettings::default();
    let features = TerminalFeatures::default();
    for page in [SettingsPage::Settings, SettingsPage::Appearance] {
        let mut sheet = SettingsSheet {
            page,
            ..SettingsSheet::default()
        };
        for area in [
            Rect::new(0, 0, 80, 24),
            Rect::new(3, 2, 120, 35),
            Rect::new(0, 0, 60, 14),
        ] {
            let (_, rows) = SettingsSheetView::geometry(area).unwrap();
            for selected in 0..sheet.rows().len() {
                sheet.selected = selected;
                let buffer = render_sheet(sheet, &settings, &features, area);
                let y = (rows.y..rows.bottom())
                    .find(|&y| sheet.row_at_for(area, rows.x + 2, y) == Some(selected))
                    .expect("selected control is visible");
                assert_eq!(buffer.cell((rows.x + 1, y)).unwrap().symbol(), "▸");
                assert_eq!(
                    sheet.row_at_for(area, rows.x, y),
                    None,
                    "left border is not a control"
                );
                assert_eq!(
                    sheet.row_at_for(area, rows.right() - 1, y),
                    None,
                    "right border is not a control"
                );
                for y in rows.y..rows.bottom() {
                    if matches!(buffer.cell((rows.x, y)).unwrap().symbol(), "┌" | "└") {
                        assert_eq!(
                            sheet.row_at_for(area, rows.x + 2, y),
                            None,
                            "group borders are not controls"
                        );
                    }
                }
            }
        }
    }
    // Tall enough for every group of the longer page to be drawn:
    // a sheet that scrolls would hide the last of them.
    let area = Rect::new(0, 0, 120, 86);
    let buffer = render_sheet(SettingsSheet::default(), &settings, &features, area);
    let text = buffer
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    for label in [
        "Playback",
        "Live coding",
        "Editor",
        "Set",
        "Audio out",
        "Computer piano",
        "Limiter",
        "Sliders",
        "Sample memory",
    ] {
        assert!(text.contains(label), "missing group {label}");
    }
    for label in ["Privacy", "Look", "Rendering", "Visuals", "Controllers"] {
        assert!(
            !text.contains(label),
            "{label} is not a first-page group any more"
        );
    }
    let appearance = render_sheet(
        SettingsSheet {
            page: SettingsPage::Appearance,
            ..SettingsSheet::default()
        },
        &settings,
        &features,
        area,
    );
    let text = appearance
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    for label in ["Look", "Editor", "Panels", "Rendering"] {
        assert!(text.contains(label), "missing appearance group {label}");
    }
    // The page is longer than a window: the groups at the far end are
    // checked from the far end, which is what a reader scrolling to
    // them sees.
    let scrolled = render_sheet(
        SettingsSheet {
            selected: ROWS.len() - 1,
            ..SettingsSheet::default()
        },
        &settings,
        &features,
        area,
    );
    let tail = scrolled
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(
        tail.contains("Sample memory"),
        "missing the page's last group"
    );
    assert!(
        !tail.contains("Sample cache"),
        "the sample cache controls live on Sources now"
    );
}

#[test]
fn advanced_rendering_cycles_only_supported_modes_and_privacy_defaults_off() {
    let mut settings = UiSettings::default();
    assert_eq!(settings.rendering, RenderingMode::Automatic);
    assert!(!settings.show_full_paths);
    let features = TerminalFeatures {
        fine_glyphs: true,
        kitty_graphics: true,
        cell_pixels: Some((10, 20)),
        ..TerminalFeatures::default()
    };
    let mut sheet = SettingsSheet {
        page: SettingsPage::Appearance,
        selected: APPEARANCE_ROWS
            .iter()
            .position(|row| *row == Row::Rendering)
            .expect("the rendering row"),
        ..SettingsSheet::default()
    };
    for expected in [
        RenderingMode::Cells,
        RenderingMode::Fine,
        RenderingMode::Kitty,
        RenderingMode::Automatic,
    ] {
        assert_eq!(
            sheet.key(KeyCode::Right, &mut settings, &features),
            SettingsAction::Changed
        );
        assert_eq!(settings.rendering, expected);
    }
    sheet.key(KeyCode::Left, &mut settings, &features);
    assert_eq!(settings.rendering, RenderingMode::Kitty);
    let cell_only = TerminalFeatures {
        sixel: true,
        ..TerminalFeatures::default()
    };
    assert_eq!(settings.rendering.resolve(&cell_only), Tier::Cells);
    sheet.key(KeyCode::Right, &mut settings, &cell_only);
    assert_eq!(settings.rendering, RenderingMode::Cells);
    sheet.key(KeyCode::Right, &mut settings, &cell_only);
    assert_eq!(
        settings.rendering,
        RenderingMode::Automatic,
        "Sixel has no renderer and must not be offered"
    );
    sheet.show_page(SettingsPage::Settings);
    sheet.selected = ROWS
        .iter()
        .position(|row| *row == Row::ShowFullPaths)
        .unwrap();
    assert_eq!(
        sheet.key(KeyCode::Char(' '), &mut settings, &features),
        SettingsAction::Changed
    );
    assert!(settings.show_full_paths);
    sheet.show_page(SettingsPage::Appearance);
    assert_eq!(
        APPEARANCE_ROWS[sheet.selected],
        Row::Rendering,
        "returning to Appearance restores the rendering control"
    );
}

/// The frame-rate row reads like a speed control: Right and Space ask
/// for more of it, Left for less, even though the ladder is written
/// fast first.
#[test]
fn the_frame_rate_row_reads_left_slow_and_right_fast() {
    let mut settings = UiSettings::default();
    let features = TerminalFeatures::default();
    let mut sheet = SettingsSheet {
        page: SettingsPage::Appearance,
        selected: APPEARANCE_ROWS
            .iter()
            .position(|row| *row == Row::FrameRate)
            .expect("the frame-rate row"),
        ..SettingsSheet::default()
    };

    assert_eq!(
        sheet.key(KeyCode::Right, &mut settings, &features),
        SettingsAction::Changed
    );
    assert_eq!(settings.frame_rate, FrameRate::Double, "right speeds up");
    assert_eq!(
        sheet.key(KeyCode::Char(' '), &mut settings, &features),
        SettingsAction::Changed
    );
    assert_eq!(
        settings.frame_rate,
        FrameRate::Quadruple,
        "Space mirrors right"
    );
    assert_eq!(
        sheet.key(KeyCode::Left, &mut settings, &features),
        SettingsAction::Changed
    );
    assert_eq!(
        settings.frame_rate,
        FrameRate::Double,
        "left slows back down"
    );
}

#[test]
fn about_checklist_requires_pixel_mouse_and_ignores_optional_command_chords() {
    let mut features = TerminalFeatures {
        name: "kitty".into(),
        truecolor: true,
        sync_output: true,
        keyboard: true,
        fine_glyphs: true,
        kitty_graphics: true,
        pixel_mouse: true,
        cell_pixels: Some((10, 20)),
        ..TerminalFeatures::default()
    };
    let capabilities = KeyboardCapabilities::enhanced();
    assert!(!capabilities.super_seen);
    assert!(
        terminal_checklist(&features, capabilities)
            .iter()
            .all(|(_, supported)| *supported == Some(true))
    );
    let settings = UiSettings {
        rendering: RenderingMode::Cells,
        ..UiSettings::default()
    };
    let sheet = SettingsSheet {
        page: SettingsPage::About,
        ..SettingsSheet::default()
    };
    let buffer = render_sheet(sheet, &settings, &features, Rect::new(0, 0, 80, 24));
    let text = buffer
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    for label in [
        "Terminal features · complete",
        "✓ Full colour",
        "✓ Precise sliders",
        "✓ Smooth redraws",
        "✓ Enhanced shortcuts",
        "✓ Pixel graphics",
        "✓ Shortcut profile",
        "Rendering: Cells",
    ] {
        assert!(text.contains(label), "{label} missing: {text}");
    }
    for jargon in ["⌘", "sixel", "24-bit", "cell size unknown"] {
        assert!(
            !text.contains(jargon),
            "unexpected protocol jargon {jargon}"
        );
    }
    features.pixel_mouse = false;
    let buffer = render_sheet(sheet, &settings, &features, Rect::new(0, 0, 120, 35));
    let text = buffer
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(text.contains("× Precise sliders"));
    assert!(!text.contains("Terminal features · complete"));
    features.pixel_mouse = true;
    features.cell_pixels = None;
    let checklist = terminal_checklist(&features, capabilities);
    assert_eq!(checklist[1].1, Some(false));
    assert_eq!(checklist[4].1, Some(false));
    assert!(
        terminal_checklist(&TerminalFeatures::default(), KeyboardCapabilities::legacy())
            .iter()
            .all(|(_, supported)| supported.is_none())
    );
}

/// A switch has two states, so Left, Right and Space each flip it. A
/// second press of the same key flips it back.
#[test]
fn every_change_key_flips_a_switch_rather_than_setting_it() {
    let mut settings = UiSettings::default();
    let mut sheet = SettingsSheet {
        page: SettingsPage::Appearance,
        selected: APPEARANCE_ROWS
            .iter()
            .position(|row| *row == Row::LineNumbers)
            .expect("a plain switch"),
        ..SettingsSheet::default()
    };
    let press = |sheet: &mut SettingsSheet, settings: &mut UiSettings, code| {
        sheet.key(code, settings, &TerminalFeatures::default());
        settings.line_numbers
    };
    let start = settings.line_numbers;
    for code in [KeyCode::Left, KeyCode::Right, KeyCode::Char(' ')] {
        assert_ne!(
            press(&mut sheet, &mut settings, code),
            start,
            "{code:?} flipped it"
        );
        assert_eq!(
            press(&mut sheet, &mut settings, code),
            start,
            "{code:?} flipped it back"
        );
    }
}

#[cfg(feature = "hydra")]
#[test]
fn the_webcam_rows_arrows_change_the_choice_and_show_the_camera() {
    let mut settings = UiSettings::default();
    assert!(!settings.hydra_webcam);
    let mut sheet = SettingsSheet {
        page: SettingsPage::Appearance,
        selected: APPEARANCE_ROWS
            .iter()
            .position(|row| *row == Row::HydraWebcam)
            .expect("webcam row"),
        ..SettingsSheet::default()
    };
    // The arrows step the choice as on any other row, and the preview
    // follows: a camera must not turn on unseen.
    for key in [KeyCode::Left, KeyCode::Right, KeyCode::Char(' ')] {
        settings.hydra_webcam = false;
        sheet.webcam_preview = false;
        assert_eq!(
            sheet.key(key, &mut settings, &TerminalFeatures::default()),
            SettingsAction::Changed
        );
        assert!(settings.hydra_webcam, "{key:?} chose the other value");
        assert!(sheet.webcam_preview_open(), "{key:?} showed the camera");

        // And again, from inside the open preview, which is the thing
        // that used to stop answering once the picture was up. Landing
        // back on OFF takes the picture with it: there is nothing left
        // to look at, and a preview of a camera that is off is the
        // device held open to show nobody anything.
        assert_eq!(
            sheet.key(key, &mut settings, &TerminalFeatures::default()),
            SettingsAction::Changed
        );
        assert!(!settings.hydra_webcam, "{key:?} loops back round");
        assert!(
            !sheet.webcam_preview_open(),
            "{key:?} switched it off, so the picture goes too"
        );
    }
    assert_eq!(Row::HydraWebcam.label(), "Hydra webcam");
}

/// Enter is the look, never the yes: the first press opens a preview
/// without turning the camera on, a second press puts the picture away,
/// and Esc closes the preview without closing the sheet underneath it.
#[cfg(feature = "hydra")]
#[test]
fn a_second_enter_puts_the_picture_away_and_leaves_the_choice_alone() {
    let mut settings = UiSettings::default();
    let mut sheet = SettingsSheet {
        page: SettingsPage::Appearance,
        selected: APPEARANCE_ROWS
            .iter()
            .position(|row| *row == Row::HydraWebcam)
            .expect("webcam row"),
        ..SettingsSheet::default()
    };
    assert_eq!(
        sheet.key(KeyCode::Enter, &mut settings, &TerminalFeatures::default()),
        SettingsAction::OpenWebcamPreview
    );
    assert!(!settings.hydra_webcam, "browsing here must not enable it");
    assert!(sheet.webcam_preview_open(), "the first Enter looks");
    assert_eq!(
        sheet.key(KeyCode::Enter, &mut settings, &TerminalFeatures::default()),
        SettingsAction::Nothing
    );
    assert!(
        !settings.hydra_webcam,
        "Enter is the look, not the yes - only the arrows choose"
    );
    assert!(
        !sheet.webcam_preview_open(),
        "the second Enter puts it away"
    );

    // And Esc does the same from an open picture, without closing the
    // sheet underneath it.
    sheet.key(KeyCode::Enter, &mut settings, &TerminalFeatures::default());
    assert!(sheet.webcam_preview_open());
    assert_eq!(
        sheet.key(KeyCode::Esc, &mut settings, &TerminalFeatures::default()),
        SettingsAction::Nothing,
        "Esc takes the picture, not the sheet"
    );
    assert!(!sheet.webcam_preview_open());
    assert_eq!(
        sheet.key(KeyCode::Esc, &mut settings, &TerminalFeatures::default()),
        SettingsAction::Close,
        "and the next Esc closes the sheet as ever"
    );
}

/// The shipped packs are on the Sources page, after the imports and
/// drawn apart from them. The library download starts there and shows
/// its progress pack by pack. No controls page has a row for it.
#[test]
fn the_shipped_packs_are_listed_after_the_imports_and_cached_from_there() {
    assert!(
        !ROWS.iter().any(|row| row.label() == "cache whole library"),
        "the library's download moved to Sources"
    );

    let settings = UiSettings::default();
    let features = TerminalFeatures::default();
    let area = Rect::new(0, 0, 190, 50);
    let mut sheet = SettingsSheet {
        page: SettingsPage::Sources,
        source_count: 2,
        default_count: 2,
        selected: SOURCE_CONTROL_COUNT + 2 + 2 - 1,
        ..SettingsSheet::default()
    };
    let imported = SourceRow {
        spec: "/home/me/kit".to_owned(),
        label: "kit".to_owned(),
        state: "12 sound(s)".to_owned(),
        dimmed: false,
        shipped: false,
        local: true,
        cache_fill: None,
        cache: None,
    };
    let remote = SourceRow {
        spec: "github:me/kit".to_owned(),
        label: "me/kit".to_owned(),
        state: "8 sound(s) · 10/34 cached · 4.2 MiB".to_owned(),
        dimmed: false,
        shipped: false,
        local: false,
        cache_fill: Some((10, 34)),
        cache: None,
    };
    let piano = SourceRow {
        spec: "https://strudel.b-cdn.net/piano.json".to_owned(),
        label: "piano".to_owned(),
        state: "1 sound(s) · 34/34 cached · 12.5 MiB".to_owned(),
        dimmed: false,
        shipped: true,
        local: false,
        cache_fill: Some((34, 34)),
        cache: None,
    };
    let drums = SourceRow {
        spec: "https://strudel.b-cdn.net/tidal-drum-machines.json".to_owned(),
        label: "tidal-drum-machines".to_owned(),
        state: "300 sound(s) · 1000/4000 cached".to_owned(),
        dimmed: false,
        shipped: true,
        local: false,
        cache_fill: Some((1000, 4000)),
        cache: Some(SourceCacheProgress {
            total: 4_000,
            left: 3_000,
            loading: Some("kick.wav".to_owned()),
        }),
    };
    let render =
        |sheet: SettingsSheet, precache: Option<PrecacheProgress>, sources: &[SourceRow]| {
            let theme = Theme::default();
            let mut buffer = Buffer::empty(area);
            SettingsSheetView {
                capabilities: KeyboardCapabilities::enhanced(),
                precache,
                sources: sources.to_vec(),
                ..SettingsSheetView::test_default(sheet, &settings, &features, &theme)
            }
            .render(area, &mut buffer);
            buffer_lines(&buffer, area)
        };
    let default_sources = [
        imported.clone(),
        remote.clone(),
        piano.clone(),
        drums.clone(),
    ];

    // At rest: the import first, the rule, then the packs with their
    // glyph - and the rule says how the download is started.
    let lines = render(sheet, None, &default_sources);
    let at = |needle: &str| {
        lines
            .iter()
            .position(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("{needle:?} is on the page:\n{}", lines.join("\n")))
    };
    assert!(at("sample cache") < at("fetch imports"));
    assert!(at("fetch imports") < at("cache all"));
    assert!(at("cache all") < at("refresh all"));
    assert!(at("refresh all") < at("clear cache"));
    assert!(at("clear cache") < at("user samples"));
    assert!(at("user samples") < at("kit (local)"));
    assert!(at("kit (local)") < at("me/kit"));
    assert!(at("me/kit") < at("default samples"));
    assert!(at("default samples") < at("◇ piano"));
    assert!(at("◇ piano") < at("▸ ◇ tidal-drum-machines"));
    assert!(at("▸ ◇ tidal-drum-machines") < at("Drag a sample folder"));
    assert!(
        !lines.iter().any(|line| line.contains("◇ kit")),
        "an import wears no glyph"
    );
    assert!(
        lines[at("kit (local)")].contains("12 sound(s)"),
        "{}",
        lines[at("kit (local)")]
    );
    assert!(
        lines[at("me/kit")].contains("10/34 cached") && lines[at("me/kit")].contains("4.2 MiB"),
        "{}",
        lines[at("me/kit")]
    );
    let mut on_remote = sheet;
    on_remote.selected = SOURCE_CONTROL_COUNT + 1;
    let remote_lines = render(on_remote, None, &default_sources);
    assert!(
        remote_lines
            .iter()
            .any(|line| line.contains("c caches this pack")),
        "a remote user pack can be cached from its row:\n{}",
        remote_lines.join("\n")
    );
    let mut on_local = sheet;
    on_local.selected = SOURCE_CONTROL_COUNT;
    let local_lines = render(on_local, None, &default_sources);
    assert!(
        !local_lines
            .iter()
            .any(|line| line.contains("c caches this pack")),
        "a local folder has nothing to cache:\n{}",
        local_lines.join("\n")
    );
    // The selected pack shows its address, and the one being cached
    // shows its own files coming in.
    assert_eq!(
        at("▸ ◇ tidal-drum-machines"),
        at("https://strudel.b-cdn.net/tidal-drum-machines.json")
    );
    assert!(
        lines[at("◇ tidal-drum-machines")].contains("██░░░░░░ 25% · 1000/4000 · kick.wav"),
        "{}",
        lines[at("◇ tidal-drum-machines")]
    );
    assert!(lines[at("◇ piano")].contains("1 sound(s) · 34/34 cached"));
    assert!(
        !lines.iter().any(|line| line.contains("✓ all cached")),
        "a partial pack keeps cache all quiet:\n{}",
        lines.join("\n")
    );

    let all_cached_sources = [
        imported.clone(),
        SourceRow {
            state: "8 sound(s) · 34/34 cached · 4.2 MiB".to_owned(),
            cache_fill: Some((34, 34)),
            ..remote.clone()
        },
        piano.clone(),
        SourceRow {
            cache_fill: Some((4000, 4000)),
            cache: None,
            state: "4000 sound(s) · 4000/4000 cached".to_owned(),
            ..drums.clone()
        },
    ];
    let all_cached_lines = render(sheet, None, &all_cached_sources);
    assert!(
        all_cached_lines
            .iter()
            .any(|line| line.contains("✓ all cached")),
        "every remote pack full marks cache all:\n{}",
        all_cached_lines.join("\n")
    );

    // While the whole library is being cached, the rule carries the
    // total; the page's hint says what the keys do.
    let lines = render(
        sheet,
        Some(PrecacheProgress {
            kind: PrecacheKind::Library,
            total: 4_034,
            left: 3_000,
            loading: None,
        }),
        &default_sources,
    );
    assert!(
        lines
            .iter()
            .any(|line| line.contains("default samples · 1034/4034")),
        "{}",
        lines.join("\n")
    );
    assert!(
        lines.iter().any(|line| line.contains("c caches this pack")),
        "{}",
        lines.join("\n")
    );
    assert!(
        !lines.iter().any(|line| line.contains("C caches all")),
        "cache-all is a control, not a pack shortcut:\n{}",
        lines.join("\n")
    );

    // The keys: c on a pack caches it, Enter on cache all caches
    // them all, Enter on a pack does not, and the editing keys have
    // nothing to do on a pack - but they are taken, not passed on.
    let mut changed = settings.clone();
    assert_eq!(
        sheet.key(KeyCode::Enter, &mut changed, &features),
        SettingsAction::Nothing
    );
    assert_eq!(
        sheet.key(KeyCode::Char('c'), &mut changed, &features),
        SettingsAction::CacheDefaultSource(1)
    );
    assert_eq!(
        sheet.key(KeyCode::Char('C'), &mut changed, &features),
        SettingsAction::Ignored
    );
    sheet.selected = 1;
    assert_eq!(
        sheet.key(KeyCode::Enter, &mut changed, &features),
        SettingsAction::CacheWholeLibrary
    );
    sheet.selected = SOURCE_CONTROL_COUNT + 1;
    assert_eq!(
        sheet.key(KeyCode::Char('c'), &mut changed, &features),
        SettingsAction::CacheImportSource(1),
        "c on a remote user pack caches that pack"
    );
    sheet.selected = SOURCE_CONTROL_COUNT;
    assert_eq!(
        sheet.key(KeyCode::Char('c'), &mut changed, &features),
        SettingsAction::CacheImportSource(0),
        "c on a local folder is handed to the app, which no-ops"
    );
    sheet.selected = SOURCE_CONTROL_COUNT + sheet.source_count + sheet.default_count - 1;
    for code in [
        KeyCode::Char('d'),
        KeyCode::Char(' '),
        KeyCode::Char('['),
        KeyCode::Delete,
        KeyCode::Right,
    ] {
        assert_eq!(
            sheet.key(code, &mut changed, &features),
            SettingsAction::Nothing,
            "{code:?} on a shipped pack"
        );
    }
    // Up walks back onto the first import, where the keys are the list's.
    sheet.key(KeyCode::Up, &mut changed, &features);
    sheet.key(KeyCode::Up, &mut changed, &features);
    sheet.key(KeyCode::Up, &mut changed, &features);
    assert_eq!(sheet.selected, SOURCE_CONTROL_COUNT);
    assert_eq!(
        sheet.key(KeyCode::Enter, &mut changed, &features),
        SettingsAction::RefreshSource(0)
    );
    assert_eq!(
        sheet.key(KeyCode::Char('d'), &mut changed, &features),
        SettingsAction::RemoveSource(0)
    );
    sheet.selected = 2;
    assert_eq!(
        sheet.key(KeyCode::Enter, &mut changed, &features),
        SettingsAction::RefreshAllSources
    );
    // And Up from the first row wraps to the last pack.
    sheet.selected = 0;
    sheet.key(KeyCode::Up, &mut changed, &features);
    assert_eq!(
        sheet.selected,
        SOURCE_CONTROL_COUNT + sheet.source_count + sheet.default_count - 1
    );
    assert_eq!(changed, settings, "nothing on this page is a setting");

    assert!(
        !ROWS.contains(&Row::PrecacheSources)
            && !ROWS.contains(&Row::CacheDefaults)
            && !ROWS.contains(&Row::RefreshSources)
            && !ROWS.contains(&Row::SampleCache),
        "the cache controls moved to Sources"
    );

    // The imports switch never wears the library's download; that
    // progress sits on cache all instead.
    let mut sources = SettingsSheet {
        page: SettingsPage::Sources,
        ..SettingsSheet::default()
    };
    sources.selected = 0;
    let theme = Theme::default();
    let mut buffer = Buffer::empty(area);
    SettingsSheetView {
        capabilities: KeyboardCapabilities::enhanced(),
        precache: Some(PrecacheProgress {
            kind: PrecacheKind::Library,
            total: 4_000,
            left: 3_000,
            loading: Some("kick.wav".to_owned()),
        }),
        ..SettingsSheetView::test_default(sources, &settings, &features, &theme)
    }
    .render(area, &mut buffer);
    let lines = buffer_lines(&buffer, area);
    let fetch = lines
        .iter()
        .find(|line| line.contains("fetch imports"))
        .expect("fetch imports row");
    assert!(
        fetch.contains("○ off") && !fetch.contains("1000/4000") && !fetch.contains("kick.wav"),
        "fetch imports does not follow the library download: {fetch}"
    );
    let defaults = lines
        .iter()
        .find(|line| line.contains("cache all"))
        .expect("cache all row");
    assert!(
        defaults.contains("1000/4000") && defaults.contains("kick.wav"),
        "cache all follows the library download: {defaults}"
    );
}

#[test]
fn sample_drop_hint_fits_narrow_sheets_and_stays_outside_the_scrolling_rows() {
    for width in [60, 80, 190] {
        for height in [16, 40] {
            let area = Rect::new(0, 0, width, height);
            let mut sheet = SettingsSheet {
                page: SettingsPage::Sources,
                selected: SOURCE_CONTROL_COUNT - 1,
                ..SettingsSheet::default()
            };
            sheet.settle_scroll(area);
            let (panel, rows) = sheet.geometry_for(area).expect("sheet fits");
            let text = sheet_text(
                sheet,
                &UiSettings::default(),
                &TerminalFeatures::default(),
                area,
            );
            let lines: Vec<_> = text.lines().collect();
            let hint_y = panel.bottom() - 3;
            assert!(hint_y >= rows.bottom(), "hint overlaps the list: {text}");
            assert!(
                lines[usize::from(hint_y)]
                    .contains("Drag a sample folder onto this window to import it."),
                "{width}x{height}: {text}"
            );
            assert!(lines[usize::from(hint_y + 1)].contains("a adds"));
            assert_eq!(sheet.source_row_at(area, rows.x, hint_y), None);
        }
    }
}

/// A click on the sources page lands on the row drawn there: the
/// import, the rule and the packs are found by the same lines the page
/// draws, so what is under the pointer is what gets selected - and the
/// rule and the "no imports" line, which are not rows, select nothing.
#[test]
fn a_click_on_the_sources_page_finds_the_row_drawn_there() {
    let area = Rect::new(0, 0, 120, 40);
    let sheet = SettingsSheet {
        page: SettingsPage::Sources,
        source_count: 2,
        default_count: 3,
        ..SettingsSheet::default()
    };
    let (_, rows) = sheet.geometry_for(area).expect("a sheet fits");
    let x = rows.x + 3;
    // Boxed groups: cache header + 4 controls + gap + user header +
    // 2 imports + gap + defaults header + 3 packs + footer.
    assert_eq!(sheet.source_row_at(area, x, rows.y), None, "cache header");
    assert_eq!(sheet.source_row_at(area, x, rows.y + 1), Some(0));
    assert_eq!(sheet.source_row_at(area, x, rows.y + 2), Some(1));
    assert_eq!(sheet.source_row_at(area, x, rows.y + 3), Some(2));
    assert_eq!(sheet.source_row_at(area, x, rows.y + 4), Some(3));
    assert_eq!(sheet.source_row_at(area, x, rows.y + 5), None, "gap");
    assert_eq!(
        sheet.source_row_at(area, x, rows.y + 6),
        None,
        "user samples header"
    );
    assert_eq!(sheet.source_row_at(area, x, rows.y + 7), Some(4));
    assert_eq!(sheet.source_row_at(area, x, rows.y + 8), Some(5));
    assert_eq!(sheet.source_row_at(area, x, rows.y + 9), None, "gap");
    assert_eq!(
        sheet.source_row_at(area, x, rows.y + 10),
        None,
        "default samples header"
    );
    assert_eq!(sheet.source_row_at(area, x, rows.y + 11), Some(6));
    assert_eq!(sheet.source_row_at(area, x, rows.y + 13), Some(8));
    assert_eq!(sheet.source_row_at(area, x, rows.y + 14), None, "footer");
    assert_eq!(
        sheet.source_row_at(area, rows.x.saturating_sub(1), rows.y),
        None,
        "beside the list"
    );

    // No imports: empty-state line sits in the user box.
    let none_imported = SettingsSheet {
        source_count: 0,
        ..sheet
    };
    assert_eq!(none_imported.source_row_at(area, x, rows.y), None);
    assert_eq!(none_imported.source_row_at(area, x, rows.y + 1), Some(0));
    assert_eq!(none_imported.source_row_at(area, x, rows.y + 2), Some(1));
    assert_eq!(none_imported.source_row_at(area, x, rows.y + 3), Some(2));
    assert_eq!(none_imported.source_row_at(area, x, rows.y + 4), Some(3));
    assert_eq!(
        none_imported.source_row_at(area, x, rows.y + 5),
        None,
        "gap"
    );
    assert_eq!(
        none_imported.source_row_at(area, x, rows.y + 6),
        None,
        "user samples header"
    );
    assert_eq!(
        none_imported.source_row_at(area, x, rows.y + 7),
        None,
        "no imports yet"
    );
    assert_eq!(
        none_imported.source_row_at(area, x, rows.y + 8),
        None,
        "gap"
    );
    assert_eq!(
        none_imported.source_row_at(area, x, rows.y + 9),
        None,
        "default samples header"
    );
    assert_eq!(none_imported.source_row_at(area, x, rows.y + 10), Some(4));

    // Another page answers nothing, and so does an empty list.
    let advanced = SettingsSheet { ..sheet };
    assert_eq!(advanced.source_row_at(area, x, rows.y), None);
    let empty = SettingsSheet {
        source_count: 0,
        default_count: 0,
        ..sheet
    };
    assert_eq!(empty.source_row_at(area, x, rows.y), None, "cache header");
    assert_eq!(empty.source_row_at(area, x, rows.y + 1), Some(0));
    assert_eq!(empty.source_row_at(area, x, rows.y + 2), Some(1));
    assert_eq!(empty.source_row_at(area, x, rows.y + 3), Some(2));
    assert_eq!(empty.source_row_at(area, x, rows.y + 4), Some(3));

    // Scrolled: a list taller than the sheet is found where it is
    // drawn - through the same settled window the page renders, so a
    // click lands on the row the pointer is over and the cursor is
    // among the lines shown, wherever the margin put it.
    let short = Rect::new(0, 0, 120, 12);
    let mut tall = SettingsSheet {
        source_count: 0,
        default_count: 40,
        selected: 42,
        ..sheet
    };
    tall.settle_scroll(short);
    let (_, rows) = tall.geometry_for(short).expect("a sheet fits");
    let last = rows.bottom() - 1;
    let window = tall.first_sources(usize::from(rows.height).max(1), 0, 40);
    let lines = source_lines(0, 40);
    let expected = match lines.get(window + usize::from(last - rows.y)) {
        Some(SourceLine::Row(index)) | Some(SourceLine::Control(index)) => Some(*index),
        _ => None,
    };
    assert_eq!(
        tall.source_row_at(short, rows.x + 3, last),
        expected,
        "the bottom line answers with the row the settled window draws there"
    );
    assert!(
        (rows.y..rows.bottom())
            .filter_map(|y| tall.source_row_at(short, rows.x + 3, y))
            .any(|index| index == 42),
        "the selected pack is among the lines shown"
    );
}

/// A pack's row counts its files down, names the one in hand, and
/// reads as on disk once they are in.
#[test]
fn a_shipped_packs_row_follows_its_files() {
    let mut progress = SourceCacheProgress {
        total: 200,
        left: 200,
        loading: None,
    };
    assert_eq!(progress.label(), "░░░░░░░░ 0% · 0/200");
    progress.left = 50;
    progress.loading = Some("snare.wav".to_owned());
    assert_eq!(progress.label(), "██████░░ 75% · 150/200 · snare.wav");
    progress.left = 0;
    assert!(!progress.done(), "a file still in hand is not done");
    progress.loading = None;
    assert!(progress.done());
    assert_eq!(progress.label(), "200 file(s) on disk");
}

/// The pre-cache row counts its files down, names the one in hand,
/// and reads "cached" once they are in.
#[test]
fn the_precache_row_follows_the_files() {
    let mut progress = PrecacheProgress {
        kind: PrecacheKind::Imports,
        total: 418,
        left: 418,
        loading: None,
    };
    assert_eq!(progress.value(), "● on · 0/418");
    assert_eq!(
        progress.explain().as_deref(),
        Some("░░░░░░░░░░ 0% · 418 to go")
    );
    progress.left = 247;
    progress.loading = Some("piano_3.wav".to_owned());
    assert_eq!(progress.value(), "● on · 171/418");
    assert_eq!(
        progress.explain().as_deref(),
        Some("████░░░░░░ 40% · syncing piano_3.wav · 247 to go")
    );
    progress.left = 0;
    assert!(!progress.done(), "a file still in hand is not done");
    progress.loading = None;
    assert!(progress.done());
    assert_eq!(progress.value(), "● on · 418 fetched");
    assert_eq!(progress.explain(), None, "the row's own line is back");
}

/// A sheet with more rows than it can draw says how many are hidden.
///
/// It scrolled silently: the last row drawn looked exactly like the
/// last row there was, so a page taller than the terminal hid its end
/// and nothing on screen said so.
#[test]
fn a_scrolled_sheet_says_how_much_is_off_the_screen() {
    let settings = UiSettings::default();
    let features = TerminalFeatures::default();
    let text_at = |height: u16, selected: usize| {
        let area = Rect::new(0, 0, 120, height);
        render_sheet(
            SettingsSheet {
                selected,
                ..SettingsSheet::default()
            },
            &settings,
            &features,
            area,
        )
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>()
    };

    // The hint itself says `↑/↓ select`, so the count is read from the
    // words around "more" rather than from an arrow anywhere.
    let counted = |text: &str| -> String {
        // The LAST "more" on the sheet: a help line further up says
        // "gives low frequencies more travel".
        let at = text.rfind("more").expect("a count of hidden rows");
        text[..at]
            .chars()
            .rev()
            .take(14)
            .collect::<String>()
            .chars()
            .rev()
            .collect()
    };

    // Short: the top of a long page, with the rest below it.
    let cramped = text_at(20, 0);
    let tail = counted(&cramped);
    assert!(tail.contains('↓'), "nothing said the page went on: {tail}");
    assert!(
        !tail.contains('↑'),
        "nothing is above the first row: {tail}"
    );

    // At the end of it, the other way round.
    let bottom = text_at(20, ROWS.len() - 1);
    let tail = counted(&bottom);
    assert!(tail.contains('↑'), "{tail}");

    // More room hides less. The sheet caps its own height, so a taller
    // terminal does not always fit everything - what must hold is that
    // the count follows the room.
    let hidden = |text: &str| -> usize {
        counted(text)
            .split_whitespace()
            .filter_map(|word| word.parse::<usize>().ok())
            .next_back()
            .expect("a number of hidden rows")
    };
    let taller = text_at(40, 0);
    if counted(&taller)
        .chars()
        .any(|glyph| glyph == '↓' || glyph == '↑')
    {
        assert!(
            hidden(&taller) < hidden(&cramped),
            "a taller sheet still hid as much"
        );
    }

    // And a page short enough to fit says nothing at all about
    // scrolling: no counting, no clutter.
    let short_page = {
        let area = Rect::new(0, 0, 120, 40);
        render_sheet(
            SettingsSheet {
                page: SettingsPage::Mapping,
                ..SettingsSheet::default()
            },
            &settings,
            &features,
            area,
        )
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>()
    };
    assert!(!short_page.contains("more"), "{short_page}");
}

/// The frame rate is a ladder of four, sixty is the default, and
/// nothing on it speeds the screen past sixty.
///
/// While a set plays the screen repaints at this rate whether or not
/// anything on it is a visualizer, and measured on one machine that
/// drawing took more of a core than thirty lanes of sounding DSP did.
/// It is the one control that hands those cycles back.
#[test]
fn the_frame_rate_ladder_runs_both_ways_from_the_loops_own_sixty() {
    use std::time::Duration;

    assert_eq!(UiSettings::default().frame_rate, FrameRate::Smooth);
    assert_eq!(
        FrameRate::Smooth.interval(),
        Duration::from_micros(16_667),
        "the default is the rate the loop was fixed at"
    );

    // Every step forwards is slower than the one before it, from the
    // top of the ladder to the bottom, and round it comes back.
    let mut rate = FrameRate::Quadruple;
    let mut seen = vec![rate];
    for _ in 1..FrameRate::LADDER.len() {
        let next = rate.step(true);
        assert!(
            next.interval() > rate.interval(),
            "{} is not slower than {}",
            next.label(),
            rate.label()
        );
        rate = next;
        seen.push(rate);
    }
    assert_eq!(rate, FrameRate::Thrift, "the bottom of the ladder");
    assert_eq!(rate.step(true), FrameRate::Quadruple, "round the far end");
    assert_eq!(
        FrameRate::Quadruple.step(false),
        FrameRate::Thrift,
        "and backwards from the top is the slowest"
    );
    assert_eq!(
        FrameRate::Thrift.interval(),
        Duration::from_micros(125_000),
        "eight a second"
    );

    // The two rungs above the default really are faster: the loop's
    // floor was taken off when they were added, and a ladder whose
    // fast end is silently clamped to 60 is a lie told in a menu.
    assert!(
        FrameRate::Double.interval() < FrameRate::Smooth.interval(),
        "120 must outrun 60"
    );
    assert!(
        FrameRate::Quadruple.interval() < FrameRate::Double.interval(),
        "240 must outrun 120"
    );

    // Every rung survives the preferences file, and a line nobody can
    // read is the default rather than a guess at a number.
    assert_eq!(seen.len(), FrameRate::LADDER.len(), "every rung walked");
    for rate in seen {
        assert_eq!(FrameRate::parse(rate.key()), rate, "{}", rate.label());
    }
    assert_eq!(FrameRate::parse("90"), FrameRate::Smooth);
    assert_eq!(FrameRate::parse(""), FrameRate::Smooth);
}

/// The master limiter is off by default, and one switch turns it on.
/// It adds five milliseconds of lookahead, and the output clips at full
/// scale with or without it, so it must be a choice.
#[test]
fn the_master_limiter_is_off_until_it_is_asked_for() {
    assert_eq!(
        UiSettings::default().master_limiter(),
        None,
        "the studio opens with the output undelayed"
    );

    // The mode row is a ring of characters and nothing else: off is
    // the switch's answer, and a mode row that could also turn the
    // limiter off would be two controls for one state.
    let mut character = rustel_audio::LimiterCharacter::default();
    for _ in 0..rustel_audio::LimiterCharacter::ALL.len() {
        character = step_limiter_character(character, true);
    }
    assert_eq!(
        character,
        rustel_audio::LimiterCharacter::default(),
        "round the ladder and home"
    );
    assert_eq!(
        step_limiter_character(rustel_audio::LimiterCharacter::default(), false),
        rustel_audio::LimiterCharacter::ALL
            .last()
            .copied()
            .expect("a ladder with stops on it"),
        "backwards from the first lands on the last"
    );

    // The ceiling and the mode are settings of their own, and they
    // survive being switched off. A player who set -6 warm and then
    // turned the limiter off to hear something gets -6 warm back, not
    // the default.
    let mut settings = UiSettings::default();
    for _ in 0..10 {
        settings.master_limiter_ceiling_db =
            step_limiter_ceiling(settings.master_limiter_ceiling_db, false);
    }
    assert!((settings.master_limiter_ceiling_db + 6.0).abs() < 1e-6);
    settings.master_limiter_character = rustel_audio::LimiterCharacter::Warm;
    settings.master_limiter_on = true;
    let asked = rustel_audio::LimiterSettings {
        threshold_db: -6.0,
        character: rustel_audio::LimiterCharacter::Warm,
    };
    assert_eq!(settings.master_limiter(), Some(asked));
    settings.master_limiter_on = false;
    assert_eq!(settings.master_limiter(), None, "the switch is the switch");
    assert_eq!(
        settings.limiter_default(),
        asked,
        "and what a set added from here starts with is still there"
    );
    settings.master_limiter_on = true;
    assert_eq!(
        settings.master_limiter(),
        Some(asked),
        "off and on again kept the ceiling and the mode"
    );

    // And it stops at both ends rather than wrapping: a press that
    // took the floor round to full scale would be a hand slipping off
    // the range onto no protection at all.
    let mut ceiling = 0.0;
    for _ in 0..200 {
        ceiling = step_limiter_ceiling(ceiling, true);
    }
    assert!((ceiling - 0.0).abs() < 1e-6, "{ceiling}");
    for _ in 0..200 {
        ceiling = step_limiter_ceiling(ceiling, false);
    }
    assert!(
        (ceiling - MASTER_LIMITER_FLOOR_DB).abs() < 1e-6,
        "{ceiling}"
    );
}

/// The fade steps round its ladder, keeps its name in the preferences,
/// and reads back; a name it does not know is the theme's own.
#[test]
fn the_highlight_fade_steps_and_keeps_its_name() {
    let mut fade = HighlightFade::default();
    assert_eq!(fade, HighlightFade::Theme);
    assert_eq!(fade.seconds(), None);
    fade = fade.step(false);
    // The far end of the ladder, which grew a 2 s and a 3 s rung: a
    // held mark is how a dense line is read back, and 300 ms is gone
    // before the eye reaches it.
    assert_eq!(fade, HighlightFade::Slowest, "round the far end");
    assert_eq!(fade.seconds(), Some(3.0));
    for expected in HighlightFade::LADDER {
        fade = fade.step(true);
        assert_eq!(fade, expected);
        assert_eq!(HighlightFade::parse(fade.key()), fade);
    }
    assert_eq!(HighlightFade::parse("whenever"), HighlightFade::Theme);
    let settings = UiSettings {
        highlight_fade: HighlightFade::Short,
        ..UiSettings::default()
    };
    settings.apply();
    assert_eq!(highlight_fade(), Some(0.15));
    UiSettings::default().apply();
    assert_eq!(highlight_fade(), None);
}

#[cfg(feature = "hydra")]
#[test]
fn narrow_settings_wrap_camera_guidance_and_reserve_a_square_preview() {
    use rustel_runtime::hydra::{HydraWebcamPreview, HydraWebcamState, HydraWebcamStatus};

    let settings = UiSettings {
        hydra_webcam: true,
        ..UiSettings::default()
    };
    let features = TerminalFeatures::default();
    let theme = Theme::built_in_default();
    let selected = APPEARANCE_ROWS
        .iter()
        .position(|row| *row == Row::HydraWebcam)
        .expect("webcam row");
    let area = Rect::new(0, 0, 60, tallest_page() + 10);

    let render = |status| {
        let mut buffer = Buffer::empty(area);
        SettingsSheetView {
            tier: Tier::Cells,
            hydra_webcam: Some(status),
            capabilities: KeyboardCapabilities::legacy(),
            ..SettingsSheetView::test_default(
                SettingsSheet {
                    page: SettingsPage::Appearance,
                    selected,
                    webcam_preview: true,
                    ..SettingsSheet::default()
                },
                &settings,
                &features,
                &theme,
            )
        }
        .render(area, &mut buffer);
        buffer
    };

    let buffer = render(HydraWebcamStatus {
            state: HydraWebcamState::Error,
            requested: true,
            detail: "Camera could not open. Open System Settings > Privacy > Camera, allow access, then retry."
                .into(),
            preview: None,
        });
    let text = buffer
        .content()
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect::<String>();
    for cue in ["System", "Privacy", "Camera", "retry"] {
        assert!(
            text.contains(cue),
            "missing {cue:?} from wrapped guidance: {text}"
        );
    }
    assert!(
        text.contains("┌──────────┐"),
        "the 60-column panel has a 12×6 placeholder"
    );

    let mut rgb = Vec::new();
    for y in 0..8 {
        for _ in 0..8 {
            rgb.extend_from_slice(if y < 4 { &[255, 0, 0] } else { &[0, 0, 255] });
        }
    }
    let live = render(HydraWebcamStatus {
        state: HydraWebcamState::Ready,
        requested: true,
        detail: "Camera is ready and feeding Hydra.".into(),
        preview: Some(HydraWebcamPreview {
            width: 8,
            height: 8,
            rgb,
        }),
    });
    assert!(
        live.content().iter().any(|cell| cell.symbol() == "▀"),
        "a ready frame is painted as an enlarged half-block preview"
    );
}

/// Walking a page taller than the sheet keeps rows in sight past the
/// selection, so the next setting is on screen before it is chosen; a
/// click selects without moving the page.
#[test]
fn walking_a_long_page_keeps_rows_in_sight_past_the_selection() {
    let short = Rect::new(0, 0, 120, SettingsSheetView::MIN_ROWS_SHOWN + 12);
    let mut settings = UiSettings::default();
    let features = TerminalFeatures::default();
    let mut sheet = SettingsSheet::default();
    let display = grouped_rows(ROWS);
    let (_, rows) = sheet.geometry_for(short).expect("a sheet");
    assert!(
        display.len() > usize::from(rows.height) + 4,
        "the page scrolls"
    );

    for step in 0..ROWS.len() - 1 {
        sheet.key(KeyCode::Down, &mut settings, &features);
        sheet.settle_scroll(short);
        let (_, rows) = sheet.geometry_for(short).expect("a sheet");
        let shown = usize::from(rows.height);
        let margin = crate::scroll::margin(shown);
        let line = display
            .iter()
            .position(|line| *line == DisplayRow::Control(sheet.selected))
            .expect("the selected control is drawn");
        let first = sheet.first_line(shown, &display);
        assert!(
            line >= first && line < first + shown,
            "step {step}: on screen"
        );
        // The next `margin` settings below are in sight, whatever titles
        // and blank lines lie between, as far as half the window reaches.
        let cap = shown.saturating_sub(1) / 2;
        let next: Vec<usize> = (line + 1..display.len())
            .filter(|at| matches!(display[*at], DisplayRow::Control(_)))
            .take(margin)
            .collect();
        for at in next.into_iter().filter(|at| at - line <= cap) {
            assert!(
                at < first + shown,
                "step {step}: the setting on line {at} is in sight below line {line} (first {first}, shown {shown})"
            );
        }
    }

    // Back to the top, then a click on the last row drawn: it is
    // selected, and the page stays where it is under the pointer.
    let mut sheet = SettingsSheet::default();
    for _ in 0..8 {
        sheet.key(KeyCode::Down, &mut settings, &features);
        sheet.settle_scroll(short);
    }
    let (_, rows) = sheet.geometry_for(short).expect("a sheet");
    let shown = usize::from(rows.height);
    let first = sheet.first_line(shown, &display);
    let clicked = display[first..first + shown]
        .iter()
        .rev()
        .find_map(|line| match line {
            DisplayRow::Control(index) => Some(*index),
            _ => None,
        })
        .expect("a control on screen");
    sheet.selected = clicked;
    sheet.hold_scroll = true;
    assert_eq!(sheet.first_line(shown, &display), first, "the click holds");
    sheet.key(KeyCode::Down, &mut settings, &features);
    sheet.settle_scroll(short);
    assert!(
        sheet.first_line(shown, &display) > first,
        "the next key brings the margin back"
    );
}

/// A click on a row of a group whose title is above the window leaves
/// the page where it is - the title is not pulled into view under the
/// pointer - and flipping the clicked switch by key does not scroll it
/// either. Only a key that moves the selection brings the margin back.
#[test]
fn a_click_mid_group_holds_the_page_through_a_flip() {
    let short = Rect::new(0, 0, 120, SettingsSheetView::MIN_ROWS_SHOWN + 10);
    let mut settings = UiSettings::default();
    let features = TerminalFeatures::default();
    let display = grouped_rows(ROWS);
    let mut sheet = SettingsSheet::default();
    // Walk down until the window starts inside a group, below its title.
    let mut mid_group = None;
    for _ in 0..ROWS.len() - 1 {
        sheet.key(KeyCode::Down, &mut settings, &features);
        sheet.settle_scroll(short);
        let (_, rows) = sheet.geometry_for(short).expect("a sheet");
        let shown = usize::from(rows.height);
        let first = sheet.first_line(shown, &display);
        if let Some(DisplayRow::Control(top)) = display.get(first)
            && matches!(
                display.get(first.saturating_sub(1)),
                Some(DisplayRow::Control(_))
            )
        {
            mid_group = Some((first, shown, *top));
            break;
        }
    }
    let (first, shown, top) = mid_group.expect("a window that starts mid-group");
    sheet.selected = top;
    sheet.hold_scroll = true;
    sheet.settle_scroll(short);
    assert_eq!(
        sheet.first_line(shown, &display),
        first,
        "the clicked top row stays where it was clicked"
    );
    // Flip a switch on it: Space changes a setting, not the selection.
    sheet.key(KeyCode::Char(' '), &mut settings, &features);
    sheet.settle_scroll(short);
    assert!(sheet.hold_scroll, "a flip in place keeps the hold");
    assert_eq!(sheet.first_line(shown, &display), first);
    // Up moves the selection: the margin comes back.
    sheet.key(KeyCode::Up, &mut settings, &features);
    sheet.settle_scroll(short);
    assert!(!sheet.hold_scroll);
    assert!(
        sheet.first_line(shown, &display) < first,
        "the margin is kept above"
    );
}

/// A terminal too short for the whole list still draws the sheet, with
/// the selected row among the ones it shows.
#[test]
fn a_short_terminal_scrolls_the_sheet_instead_of_blanking_it() {
    let short = Rect::new(0, 0, 120, SettingsSheetView::MIN_ROWS_SHOWN + 10);
    let (panel, rows) = SettingsSheetView::geometry(short).expect("a sheet that still draws");
    assert!(panel.height <= short.height.saturating_sub(2));
    assert!(rows.height >= SettingsSheetView::MIN_ROWS_SHOWN);
    assert!(usize::from(rows.height) < ROWS.len(), "nothing to scroll");

    let shown = usize::from(rows.height);
    // The last row is reachable…
    let last = SettingsSheet {
        selected: ROWS.len() - 1,
        ..SettingsSheet::default()
    };
    assert!(last.first_row(shown, ROWS.len()) + shown >= ROWS.len());
    // …and the first one still starts at the top.
    assert_eq!(SettingsSheet::default().first_row(shown, ROWS.len()), 0);

    // Too short for even that, and it says nothing rather than lying.
    assert!(SettingsSheetView::geometry(Rect::new(0, 0, 120, 6)).is_none());
    assert!(SettingsSheetView::geometry(Rect::new(0, 0, 40, 60)).is_none());
}

/// A port row steps off, then through each port, then off again, both
/// ways round. The clock rows on the devices panel choose their port with
/// exactly this, so it is pinned here rather than through a sheet that no
/// longer has them.
#[test]
fn a_port_row_steps_off_then_each_port_then_off() {
    let ports = vec!["IAC Bus 1".to_owned(), "MK3".to_owned()];
    let mut current = None;
    current = step_port(&current, &ports, true);
    assert_eq!(current.as_deref(), Some("IAC Bus 1"));
    current = step_port(&current, &ports, true);
    assert_eq!(current.as_deref(), Some("MK3"));
    current = step_port(&current, &ports, true);
    assert_eq!(current, None, "round to off");
    current = step_port(&current, &ports, false);
    assert_eq!(current.as_deref(), Some("MK3"), "and backwards from off");
    // A port that is gone steps as if from off, rather than sticking.
    let vanished = Some("unplugged".to_owned());
    assert_eq!(
        step_port(&vanished, &ports, true).as_deref(),
        Some("IAC Bus 1")
    );
    // With nothing to offer, it stays off.
    assert_eq!(step_port(&None, &[], true), None);
}

#[test]
fn the_sheet_walks_rows_and_flips_switches() {
    let mut settings = UiSettings::default();
    // A launch plays now until somebody asks it to wait: a studio
    // that holds the first sound back for a line reads as one that
    // did not hear the key.
    assert_eq!(settings.quantise, Quantise::Off);
    let mut sheet = SettingsSheet::default();
    assert_eq!(
        sheet.key(KeyCode::Right, &mut settings, &TerminalFeatures::default()),
        SettingsAction::Changed
    );
    assert_eq!(settings.quantise, Quantise::Beat, "the next line up");
    sheet.key(KeyCode::Left, &mut settings, &TerminalFeatures::default());
    sheet.key(KeyCode::Left, &mut settings, &TerminalFeatures::default());
    assert_eq!(
        settings.quantise,
        Quantise::Phrase(8),
        "back past off, round to the longest"
    );
    assert_eq!(Quantise::parse("8"), Quantise::Phrase(8));
    assert_eq!(Quantise::parse("1"), Quantise::Cycle);
    // Anything unreadable is the default, which is to play now.
    assert_eq!(Quantise::parse("every other tuesday"), Quantise::Off);
    assert_eq!(Quantise::Beat.unit_cycles(), Some(0.25));
    assert_eq!(Quantise::Off.unit_cycles(), None);
    // The Look group on the appearance page holds the visualizers
    // switch, among the other rows about how the studio reads.
    sheet.show_page(SettingsPage::Appearance);
    sheet.selected = APPEARANCE_ROWS
        .iter()
        .position(|row| *row == Row::Animation)
        .unwrap();
    sheet.key(
        KeyCode::Char(' '),
        &mut settings,
        &TerminalFeatures::default(),
    );
    assert!(!settings.animation);
    // From the animation row, walk up past the first row and round.
    let from = sheet.selected;
    for _ in 0..=from {
        sheet.key(KeyCode::Up, &mut settings, &TerminalFeatures::default());
    }
    assert_eq!(
        sheet.selected,
        APPEARANCE_ROWS.len() - 1,
        "wraps from the top"
    );
    assert_eq!(
        sheet.key(KeyCode::Esc, &mut settings, &TerminalFeatures::default()),
        SettingsAction::Close
    );
    settings.apply();
    assert!(!animation());
    assert!(highlights());
    UiSettings::default().apply();
    assert!(animation());
}

/// Each tab answers to its own strip of the title row.
#[test]
fn every_tab_has_its_own_click_strip() {
    let area = Rect::new(0, 0, 120, 40);
    let (panel, _) = SettingsSheetView::geometry(area).expect("fits");
    let at = |dx: u16| SettingsSheet::tab_at(area, panel.x + dx, panel.y);
    assert_eq!(at(2), Some(SettingsPage::Settings));
    assert_eq!(at(10), Some(SettingsPage::Settings));
    assert_eq!(at(12), Some(SettingsPage::Appearance));
    assert_eq!(at(23), Some(SettingsPage::Appearance));
    assert_eq!(at(25), Some(SettingsPage::Mapping));
    assert_eq!(at(33), Some(SettingsPage::Mapping));
    assert_eq!(at(35), Some(SettingsPage::Keybinds));
    assert_eq!(at(44), Some(SettingsPage::Keybinds));
    assert_eq!(at(46), Some(SettingsPage::Sources));
    assert_eq!(at(54), Some(SettingsPage::Sources));
    #[cfg(feature = "vst")]
    {
        assert_eq!(at(56), Some(SettingsPage::Vst));
        assert_eq!(at(60), Some(SettingsPage::Vst));
        assert_eq!(at(61), None);
        assert_eq!(at(62), Some(SettingsPage::Reference));
        assert_eq!(at(72), Some(SettingsPage::Reference));
        assert_eq!(at(73), None);
        assert_eq!(at(74), Some(SettingsPage::Permissions));
        assert_eq!(at(86), Some(SettingsPage::Permissions));
        assert_eq!(at(87), None);
        assert_eq!(at(88), Some(SettingsPage::Collab));
        assert_eq!(at(95), Some(SettingsPage::Collab));
        assert_eq!(at(96), None);
        assert_eq!(at(97), Some(SettingsPage::About));
        assert_eq!(at(103), Some(SettingsPage::About));
    }
    #[cfg(not(feature = "vst"))]
    {
        assert_eq!(at(55), None);
        assert_eq!(at(56), Some(SettingsPage::Reference));
        assert_eq!(at(66), Some(SettingsPage::Reference));
        assert_eq!(at(67), None);
        assert_eq!(at(68), Some(SettingsPage::Permissions));
        assert_eq!(at(80), Some(SettingsPage::Permissions));
        assert_eq!(at(81), None);
        assert_eq!(at(82), Some(SettingsPage::Collab));
        assert_eq!(at(89), Some(SettingsPage::Collab));
        assert_eq!(at(90), None);
        assert_eq!(at(91), Some(SettingsPage::About));
        assert_eq!(at(97), Some(SettingsPage::About));
    }
    assert_eq!(at(11), None, "the gap between tabs is nobody's");
    assert_eq!(at(24), None);
    assert_eq!(at(34), None);
    assert_eq!(at(45), None);

    // At 70 columns the tabs lose their padding and overflow past the right
    // edge with a `›` indicator rather than being half drawn. Each visible tab
    // answers to a click on its own label, and the corner stays.
    let area = Rect::new(0, 0, 70, 40);
    let (panel, _) = SettingsSheetView::geometry(area).expect("fits");
    let buffer = render_sheet(
        SettingsSheet::default(),
        &UiSettings::default(),
        &TerminalFeatures::default(),
        area,
    );
    let title: String = (panel.x..panel.right())
        .map(|x| buffer[(x, panel.y)].symbol())
        .collect();
    assert!(title.ends_with("›╮"), "{title}");
    for (label, page) in [
        ("general", SettingsPage::Settings),
        ("appearance", SettingsPage::Appearance),
        ("sliders", SettingsPage::Mapping),
        ("keybinds", SettingsPage::Keybinds),
        ("samples", SettingsPage::Sources),
        #[cfg(feature = "vst")]
        ("vst", SettingsPage::Vst),
        ("reference", SettingsPage::Reference),
    ] {
        let column = title[..title.find(label).expect(label)].chars().count() as u16;
        for dx in 0..label.len() as u16 {
            let click = SettingsSheet::tab_at(area, panel.x + column + dx, panel.y);
            assert_eq!(click, Some(page), "{label} in {title}");
        }
    }
    assert!(
        !title.contains("permissions"),
        "a tab that cannot fit whole before the overflow marker is not half drawn: {title}"
    );
    assert_eq!(
        SettingsSheet::tab_at(area, panel.right() - 2, panel.y),
        None,
        "overflow marker is not click-stripped as a tab"
    );
}

#[test]
fn narrow_tab_strip_scrolls_to_keep_collab_visible_and_clickable() {
    let area = Rect::new(0, 0, 68, 40);
    let (panel, _) = SettingsSheetView::geometry(area).expect("fits");
    let mut sheet = SettingsSheet::default();
    sheet.show_page(SettingsPage::Collab);

    let buffer = render_sheet(
        sheet,
        &UiSettings::default(),
        &TerminalFeatures::default(),
        area,
    );
    let title: String = (panel.x..panel.right())
        .map(|x| buffer[(x, panel.y)].symbol())
        .collect();
    assert!(title.ends_with('╮'), "{title}");
    assert!(
        title.contains('‹'),
        "scrolled narrow strip should show left overflow marker: {title}"
    );
    let collab_col = title[..title
        .find("collab")
        .unwrap_or_else(|| panic!("expected `collab` visible in scrolled strip: {title}"))]
        .chars()
        .count() as u16;
    for dx in 0.."collab".len() as u16 {
        assert_eq!(
            sheet.tab_at_in(area, panel.x + collab_col + dx, panel.y),
            Some(SettingsPage::Collab),
            "every column of rendered `collab` tab must be clickable in {title}"
        );
    }
    // Another visible tab on the scrolled strip (`permissions`) also matches
    // its exact rendered position, and stepping to `about` brings it in view.
    let perm_col = title[..title
        .find("permissions")
        .unwrap_or_else(|| panic!("expected `permissions` beside `collab` in {title}"))]
        .chars()
        .count() as u16;
    assert_eq!(
        sheet.tab_at_in(area, panel.x + perm_col, panel.y),
        Some(SettingsPage::Permissions)
    );
    sheet.show_page(SettingsPage::About);
    let about_buf = render_sheet(
        sheet,
        &UiSettings::default(),
        &TerminalFeatures::default(),
        area,
    );
    let about_title: String = (panel.x..panel.right())
        .map(|x| about_buf[(x, panel.y)].symbol())
        .collect();
    assert!(about_title.contains('‹'), "{about_title}");
    assert!(
        !about_title.contains('›'),
        "at the rightmost tab there is no right overflow: {about_title}"
    );
    let about_col = about_title[..about_title
        .find("about")
        .unwrap_or_else(|| panic!("expected `about` visible in {about_title}"))]
        .chars()
        .count() as u16;
    assert_eq!(
        sheet.tab_at_in(area, panel.x + about_col, panel.y),
        Some(SettingsPage::About)
    );
}

#[test]
fn about_renders_cached_capability_audio_and_safety_facts() {
    // Two rows taller than the tallest page of controls, which is what
    // `geometry` asks for before it will draw at all.
    let area = Rect::new(0, 0, 120, tallest_page() + 10);
    let mut buffer = Buffer::empty(area);
    let settings = UiSettings::default();
    let features = TerminalFeatures::default();
    let theme = Theme::default();
    let device = StudioDeviceInfo {
        stream_id: 7,
        registry: std::sync::Arc::new(rustel_runtime::capability_registry_for_dispatch(
            rustel_audio::DspDispatch::portable(),
        )),
        audio: rustel_runtime::AudioStreamFacts::new(
            rustel_runtime::AudioOutputFacts::new(
                rustel_runtime::AudioHost::cpal("alsa"),
                "test output",
                48_000,
                2,
                Some(rustel_runtime::AudioSampleFormat::F32),
                128,
                Some(256),
            ),
            None,
        ),
        allocator_tripwire_armed: true,
    };
    let mut pressure = EnginePressureSnapshot::default();
    pressure.device.callback_allocations = 3;
    let mut view = SettingsSheetView {
        tier: Tier::Cells,
        build_features: &["device-audio", "studio"],
        device: Some(&device),
        pressure: Some(&pressure),
        capabilities: KeyboardCapabilities::legacy(),
        ..SettingsSheetView::test_default(
            SettingsSheet {
                page: SettingsPage::About,
                ..SettingsSheet::default()
            },
            &settings,
            &features,
            &theme,
        )
    };

    // The live device overrides the configured Auto fallback. Stopping
    // removes only its stream facts and restores that fallback selection.
    assert_eq!(
        about_report(&view).runtime.acceleration_preference,
        "portable"
    );
    view.device = None;
    let fallback = about_report(&view);
    assert_eq!(fallback.runtime.acceleration_preference, "auto");
    assert!(fallback.audio.is_none());
    assert_eq!(fallback.build.features, ["device-audio", "studio"]);
    view.device = Some(&device);
    view.render(area, &mut buffer);
    let (_, rows) = SettingsSheetView::geometry(area).expect("about geometry");
    assert!(
        (rows.y..rows.bottom()).all(|y| (rows.x..rows.right()).all(|x| buffer
            .cell((x, y))
            .is_some_and(|cell| cell.bg == theme.overlay))),
        "About content must keep the opaque settings-sheet background"
    );
    let text = buffer
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(text.contains("portable scalar dsp"));
    assert!(text.contains("policy portable"));
    assert!(
        text.contains("✓ portable scalar dsp"),
        "the cipher markers are spelled out"
    );
    assert!(text.contains("alsa · test output"));
    assert!(text.contains("requested 128 · host 256"));
    assert!(text.contains("alloc 3"));
    assert!(text.contains("features device-audio,studio"));
}
/// The mapping page: the grid walks with the arrows the way it reads,
/// Enter learns the slot under the cursor, Space unbinds it, and the
/// spellings a slot is saved by round-trip.
#[test]
fn the_mapping_slots_walk_learn_and_unbind() {
    use crossterm::event::KeyCode;
    let mut sheet = SettingsSheet::default();
    let mut settings = UiSettings::default();
    let features = TerminalFeatures::default();
    assert_eq!(
        settings.mappings, [None; MAPPING_SLOTS],
        "nothing bound out of the box"
    );
    // Tab reaches the page from the first one, and lands on slot 1.
    sheet.selected = 7;
    sheet.key(KeyCode::Tab, &mut settings, &features);
    sheet.key(KeyCode::Tab, &mut settings, &features);
    assert!(sheet.shows_mapping());
    assert_eq!(sheet.selected, 0);
    // Across, then down, then round: the grid reads the way it looks.
    sheet.key(KeyCode::Right, &mut settings, &features);
    assert_eq!(sheet.selected, 1);
    sheet.key(KeyCode::Down, &mut settings, &features);
    assert_eq!(sheet.selected, 1 + usize::from(MAPPING_COLUMNS));
    sheet.key(KeyCode::Up, &mut settings, &features);
    assert_eq!(sheet.selected, 1);
    sheet.key(KeyCode::Left, &mut settings, &features);
    sheet.key(KeyCode::Left, &mut settings, &features);
    assert_eq!(
        sheet.selected,
        MAPPING_SLOTS - 1,
        "left off the first wraps"
    );
    sheet.selected = 2;
    assert_eq!(
        sheet.key(KeyCode::Enter, &mut settings, &features),
        SettingsAction::LearnSlot(2)
    );
    assert_eq!(
        sheet.key(KeyCode::Char(' '), &mut settings, &features),
        SettingsAction::ClearSlot(2)
    );
    assert_eq!(
        sheet.key(KeyCode::Delete, &mut settings, &features),
        SettingsAction::ClearSlot(2)
    );
    // Esc and Tab stay the sheet's: a page cannot trap anyone.
    assert_eq!(
        sheet.key(KeyCode::Esc, &mut settings, &features),
        SettingsAction::Close
    );

    // A slot's spelling, both ways, for both kinds of control.
    let knob = MappingSource::Knob(SliderCc {
        controller: 74,
        channel: Some(2),
    });
    assert_eq!(knob.key(), "cc74/ch2");
    assert_eq!(knob.chip(), "cc74·2");
    assert_eq!(MappingSource::parse("cc74/ch2"), Some(knob));
    assert_eq!(
        MappingSource::parse("cc90"),
        Some(MappingSource::Knob(SliderCc {
            controller: 90,
            channel: None
        })),
        "a Launchkey's faders are cc90-93; a Maschine's are cc70-77 - \
         which is exactly why nothing is bound by default"
    );
    assert_eq!(
        MappingSource::parse("y2"),
        Some(MappingSource::Stick(StickAxis::Y2))
    );
    assert_eq!(MappingSource::parse("off"), None);
    assert_eq!(MappingSource::parse(""), None);
    assert_eq!(MappingSource::parse("nonsense"), None, "not silently x1");
    assert_eq!(StickAxis::parse("y2"), StickAxis::Y2);
    assert_eq!(StickAxis::Y2.index(), Some(3));
    assert_eq!(StickAxis::from_index(2), StickAxis::X2);
    assert!(StickAxis::Y1.is_vertical());
    let plain = SliderCc {
        controller: 74,
        channel: Some(2),
    };
    assert!(plain.matches(74, 2) && !plain.matches(74, 3));
    assert!(SliderCc::DEFAULT.matches(1, 9), "any channel");
    assert_eq!(plain.label(), "cc74 · ch2");
}

/// Every slot has a box, the boxes do not overlap, and the box a click
/// lands on is the box the eye is on.
#[test]
fn every_mapping_slot_has_a_box_the_pointer_can_find() {
    let rows = Rect::new(2, 3, 66, 14);
    let grid = SlotGrid::new(rows).expect("room for the grid");
    let mut seen: Vec<Rect> = Vec::new();
    for slot in 0..MAPPING_SLOTS {
        let cell = grid.cell(slot).expect("a box for every slot");
        assert!(rows.union(cell) == rows, "slot {slot} escaped the page");
        for other in &seen {
            assert!(
                other.intersection(cell).is_empty(),
                "slot {slot} overlaps {other:?}"
            );
        }
        assert_eq!(grid.at(cell.x, cell.y), Some(slot));
        assert_eq!(grid.at(cell.right() - 1, cell.bottom() - 1), Some(slot));
        seen.push(cell);
    }
    assert_eq!(grid.at(0, 0), None, "off the page is off the grid");
    // Too narrow for a readable box is no grid at all, rather than a
    // grid of boxes with nothing legible in them.
    assert!(SlotGrid::new(Rect::new(0, 0, 20, 14)).is_none());
}

/// A slot box says what drives it, what it drives and where that fader
/// stands; a slot waiting on a control says so; an unbound one says
/// that, rather than pretending to a mapping it has not got.
#[test]
fn the_mapping_page_draws_what_each_slot_is_doing() {
    let mut sheet = SettingsSheet::default();
    sheet.show_page(SettingsPage::Mapping);
    let settings = UiSettings::default();
    let features = TerminalFeatures::default();
    let theme = Theme::built_in_default();
    let mut mappings: [SlotView; MAPPING_SLOTS] = Default::default();
    mappings[0] = SlotView {
        chip: "cc74·2".into(),
        takeover: "scaled",
        fader: "lpf".into(),
        notch: Some(0.5),
        live: true,
        learning: false,
    };
    mappings[1] = SlotView {
        learning: true,
        ..SlotView::default()
    };
    let area = Rect::new(0, 0, 120, 34);
    let mut buffer = Buffer::empty(area);
    SettingsSheetView {
        tier: Tier::Fine,
        mappings,
        capabilities: KeyboardCapabilities::legacy(),
        ..SettingsSheetView::test_default(sheet, &settings, &features, &theme)
    }
    .render(area, &mut buffer);
    let text = buffer_lines(&buffer, area).join("\n");
    assert!(text.contains(" sliders "), "the page has a tab: {text}");
    assert!(text.contains("cc74·2 → lpf"), "{text}");
    assert!(text.contains("move a control…"), "{text}");
    assert!(text.contains("- not assigned"), "{text}");
    assert!(text.contains('█'), "the bound slot draws its fader: {text}");
    assert!(text.contains("Enter learns"), "{text}");
    // A bound slot says how it reads its control, without anyone
    // having to press something to find out.
    assert!(text.contains("1 \u{00b7} scaled"), "{text}");
    assert!(text.contains("t reads it another way"), "{text}");
}

/// The vst page lists every plugin the scan found below the folders,
/// each with its state, and the cursor walks down into the rows.
#[cfg(feature = "vst")]
#[test]
fn the_vst_page_lists_the_plugins_the_scan_found() {
    let settings = UiSettings::default();
    let features = TerminalFeatures::default();
    let theme = Theme::default();
    // The page lists four groups: a taller frame fits the plugins of
    // the scan under the folders.
    let vst = VstPage {
        folders: vec![
            VstFolder {
                path: "~/Music/vst".into(),
                standard: false,
            },
            VstFolder {
                path: "/Library/Audio/Plug-Ins/VST3".into(),
                standard: true,
            },
        ],
        scanned: vec![
            VstScanned {
                name: "Tone".into(),
                state: "ready".into(),
                audio_thread: false,
                presets: 0,
            },
            VstScanned {
                name: "Kick".into(),
                state: "found".into(),
                audio_thread: true,
                presets: 2,
            },
        ],
        preset_folders: Vec::new(),
        open_presets: Vec::new(),
        plugins: 2,
        scan: Some(rustel_runtime::vst::ScanProgress {
            read: 3,
            bundles: 124,
            plugin: "Shell › Comp".into(),
        }),
        filter: None,
        shown: Vec::new(),
    };
    let mut sheet = SettingsSheet {
        page: SettingsPage::Vst,
        vst_folder_count: 1,
        vst_standard_count: 1,
        vst_scanned_count: 2,
        ..Default::default()
    };
    let frame = Rect::new(0, 0, 120, 46);
    let mut buffer = Buffer::empty(frame);
    SettingsSheetView {
        capabilities: KeyboardCapabilities::legacy(),
        vst: vst.clone(),
        ..SettingsSheetView::test_default(sheet, &settings, &features, &theme)
    }
    .render(frame, &mut buffer);
    let text = buffer_lines(&buffer, frame).join("\n");
    assert!(text.contains("scanned plugins"), "{text}");
    assert!(text.contains("preset folders"), "{text}");
    assert!(
        text.contains("none yet · Enter on add preset folder adds one"),
        "{text}"
    );
    assert!(text.contains("Tone · ready"), "{text}");
    assert!(!text.contains("Tone · ready ·"), "{text}");
    assert!(
        text.contains("Kick · found (2) · audio thread only"),
        "{text}"
    );
    assert!(
        text.contains("scanning · 3 of 124 bundles · Shell › Comp"),
        "{text}"
    );
    // The rows are part of the walk: six Downs from the first action
    // reach the last plugin, and the hint under the list says so. Space
    // on a plugin turns its switch on or off, and does nothing on a
    // folder.
    let mut walked = UiSettings::default();
    let mut walk = |sheet: &mut SettingsSheet, code| sheet.key(code, &mut walked, &features);
    let (down, space) = (KeyCode::Down, KeyCode::Char(' '));
    for _ in 0..4 {
        walk(&mut sheet, down);
    }
    // The folders the player added and the standard folders take no
    // switch.
    assert_eq!(walk(&mut sheet, space), SettingsAction::Ignored);
    walk(&mut sheet, down);
    assert_eq!(walk(&mut sheet, space), SettingsAction::Ignored);
    walk(&mut sheet, down);
    assert_eq!(
        walk(&mut sheet, space),
        SettingsAction::ToggleAudioThread(0)
    );
    walk(&mut sheet, down);
    assert_eq!(sheet.selected, 7);
    assert_eq!(
        walk(&mut sheet, space),
        SettingsAction::ToggleAudioThread(1)
    );
    let mut buffer = Buffer::empty(frame);
    SettingsSheetView {
        capabilities: KeyboardCapabilities::legacy(),
        vst,
        ..SettingsSheetView::test_default(sheet, &settings, &features, &theme)
    }
    .render(frame, &mut buffer);
    let text = buffer_lines(&buffer, frame).join("\n");
    assert!(
        text.contains("Enter lists the presets · Space turns audio thread only on or off"),
        "{text}"
    );
    assert!(
        text.contains("2 plugins found · a letter jumps to its plugins"),
        "{text}"
    );
    assert!(text.contains("▸ Kick"), "{text}");
}

#[test]
fn formatting_rows_step_indent_width_chains_spacing_and_format_on_save() {
    use rustel_runtime::{ChainStyle, LaneSpacing};

    let mut settings = UiSettings::default();
    let mut sheet = SettingsSheet::default();
    let features = TerminalFeatures::default();

    // Walk down to the Formatting group at the end of General.
    let total = sheet.rows().len();
    sheet.selected = total - 5;
    assert_eq!(
        sheet.key(KeyCode::Right, &mut settings, &features),
        SettingsAction::Changed
    );
    assert_eq!(settings.format.indent_label(), "4 spaces");
    assert_eq!(
        sheet.key(KeyCode::Right, &mut settings, &features),
        SettingsAction::Changed
    );
    assert_eq!(settings.format.indent_label(), "tabs");
    assert!(settings.format.options.use_tabs);

    sheet.selected = total - 4;
    assert_eq!(
        sheet.key(KeyCode::Right, &mut settings, &features),
        SettingsAction::Changed
    );
    assert_eq!(settings.format.options.line_width, 100);

    sheet.selected = total - 3;
    assert_eq!(
        sheet.key(KeyCode::Right, &mut settings, &features),
        SettingsAction::Changed
    );
    assert_eq!(settings.format.options.chain_style, ChainStyle::Multiline);

    sheet.selected = total - 2;
    assert_eq!(
        sheet.key(KeyCode::Right, &mut settings, &features),
        SettingsAction::Changed
    );
    assert_eq!(
        settings.format.options.blank_lines_between_lanes,
        LaneSpacing::None
    );

    sheet.selected = total - 1;
    assert_eq!(
        sheet.key(KeyCode::Right, &mut settings, &features),
        SettingsAction::Changed
    );
    assert!(settings.format.format_on_save);
}
