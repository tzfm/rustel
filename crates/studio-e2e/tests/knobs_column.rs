//! The knobs column: the call under the caret becomes rails, a rail writes
//! the score, the far-left stop takes an entry out and a move right puts it
//! back, and the column follows the caret from call to call.

// The engine's `silent` output refuses to open unless this process's
// allocator is the audio-callback tripwire - the callback must be provably
// allocation-free, and a global allocator can only come from a binary. See
// `crates/studio/tests/studio_live_engine.rs` for the same contract.
#[global_allocator]
static AUDIO_CALLBACK_ALLOCATOR: rustel_audio::tripwire::TripwireAlloc =
    rustel_audio::tripwire::TripwireAlloc;

use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEventKind};
use rustel_studio_e2e::{Hermetic, PanelKind, hermetic, row_containing};

/// A studio over `score`, saved and settled, with the caret one key left of
/// the last line's end - inside the last call, before its closing paren.
fn studio_over(score: &str) -> Hermetic {
    let mut studio = hermetic();
    studio.chord("ctrl+a");
    studio.type_text(score);
    studio.chord("ctrl+s");
    studio.settle();
    studio.press(KeyCode::End, KeyModifiers::NONE);
    studio.press(KeyCode::Left, KeyModifiers::NONE);
    studio
}

/// View ▸ Knobs, the column's one door: it ships with no chord.
fn open_knobs(studio: &mut Hermetic) {
    studio.press(KeyCode::F(1), KeyModifiers::NONE);
    studio.press(KeyCode::Char('v'), KeyModifiers::NONE);
    studio.press(KeyCode::Char('k'), KeyModifiers::NONE);
    assert!(!studio.menu_open(), "the toggle closes the bar");
}

/// The column's own cells: the rightmost stretch of each row, where the
/// rails live. The column's title shows only while it has the keyboard,
/// so once the score has the keys the reading says which call it reads.
fn column_text(rows: &[String]) -> Vec<String> {
    const WIDTH: usize = 26;
    rows.iter()
        .map(|row| {
            let chars: Vec<char> = row.chars().collect();
            let take = chars.len().min(WIDTH);
            chars[chars.len() - take..].iter().collect()
        })
        .collect()
}

/// The call under the caret becomes rails: its name in the column's title,
/// each numeric entry a label with its value. Esc hands the keyboard back
/// and the column stays, the way the desk does.
#[test]
fn the_call_under_the_caret_becomes_rails() {
    let mut studio = studio_over("$: note(\"c3\").s(\"sine\").set({ cutoff: 800, resonance: 5 })");
    assert_eq!(studio.errors(), None, "the score plays");
    open_knobs(&mut studio);
    assert_eq!(studio.focus(), Some(PanelKind::Knobs));
    row_containing(&studio.rows(), "knobs · set");
    let rail_row = |rows: &[String], label: &str, value: &str| {
        rows.iter()
            .any(|row| row.contains(label) && row.contains(value) && !row.contains(':'))
    };
    assert!(
        rail_row(&column_text(&studio.rows()), "cutoff", "800"),
        "the column's own row for the cutoff, not the score's:\n{}",
        column_text(&studio.rows()).join("\n")
    );
    assert!(
        studio.score().contains("cutoff: 800"),
        "the score keeps what it wrote:\n{}",
        studio.score()
    );

    assert!(
        column_text(&studio.rows())
            .iter()
            .any(|row| row.contains("⌫ off")),
        "the footer names the key that takes the entry out:\n{}",
        column_text(&studio.rows()).join("\n")
    );

    studio.press(KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(studio.focus(), None, "Esc returns the keyboard");
    assert!(
        rail_row(&column_text(&studio.rows()), "resonance", "5"),
        "the column stays with its rows:\n{}",
        column_text(&studio.rows()).join("\n")
    );
}

/// One move on a rail writes the score: the number under the label changes
/// in place, and the status says what it became.
#[test]
fn a_move_on_a_rail_writes_the_score() {
    let mut studio = studio_over("$: note(\"c3\").s(\"sine\").set({ pan: 0.5, cutoff: 800 })");
    open_knobs(&mut studio);

    // The first rail is the pan, 0 to 1 as the reference gives it.
    studio.press(KeyCode::Right, KeyModifiers::NONE);
    studio.settle();
    assert!(
        studio.score().contains("pan: 0.51"),
        "the rail writes the score in place:\n{}",
        studio.score()
    );
    assert!(
        studio.status().contains("pan 0.51"),
        "the status says the value: {}",
        studio.status()
    );

    studio.press(KeyCode::Left, KeyModifiers::NONE);
    studio.settle();
    assert!(
        studio.score().contains("pan: 0.5,"),
        "and back:\n{}",
        studio.score()
    );
    assert_eq!(
        studio.errors(),
        None,
        "every write is a score the engine plays"
    );
}

/// e opens the form on the rail's four numbers, and Enter writes the typed
/// value into the score. A value past a bound moves the bound with it.
#[test]
fn the_form_writes_an_exact_value() {
    let mut studio = studio_over("$: note(\"c3\").s(\"sine\").set({ cutoff: 800, pan: 0.5 })");
    open_knobs(&mut studio);

    studio.press(KeyCode::Char('e'), KeyModifiers::NONE);
    row_containing(&studio.rows(), "value");
    studio.type_text("1200");
    studio.press(KeyCode::Enter, KeyModifiers::NONE);
    studio.settle();
    assert!(
        studio.score().contains("cutoff: 1200"),
        "Enter writes the exact value:\n{}",
        studio.score()
    );
    assert!(
        studio.status().contains("cutoff is 1200"),
        "the status says the value: {}",
        studio.status()
    );

    // Past the cutoff's 20000: written as typed, and the top moves to it.
    studio.press(KeyCode::Char('e'), KeyModifiers::NONE);
    studio.type_text("30000");
    studio.press(KeyCode::Enter, KeyModifiers::NONE);
    studio.press(KeyCode::End, KeyModifiers::NONE);
    studio.settle();
    assert!(
        studio.score().contains("cutoff: 30000"),
        "the value and its new top:\n{}",
        studio.score()
    );
}

/// The form remembers the bounds it set, so the rail it leaves behind
/// holds its value at the ceiling the form wrote.
#[test]
fn the_form_remembers_its_bounds() {
    let mut studio = studio_over("$: note(\"c3\").s(\"sine\").set({ cutoff: 800 })");
    open_knobs(&mut studio);

    // max: select the field's own text and type over it.
    studio.press(KeyCode::Char('e'), KeyModifiers::NONE);
    studio.press(KeyCode::Tab, KeyModifiers::NONE);
    studio.press(KeyCode::Tab, KeyModifiers::NONE);
    studio.press(KeyCode::Char('a'), KeyModifiers::CONTROL);
    studio.type_text("800");
    studio.press(KeyCode::Enter, KeyModifiers::NONE);
    studio.settle();

    // The remembered ceiling holds the rail: a move right cannot pass
    // 800, where the cutoff's own range would go on to 20000.
    studio.press(KeyCode::Right, KeyModifiers::NONE);
    studio.settle();
    assert!(
        studio.score().contains("cutoff: 800"),
        "the remembered bound holds the value:\n{}",
        studio.score()
    );
}

/// A rail stops at the engine's own limit: the top of `unison` is the 32
/// voices the voice renders, and the score it writes still plays.
#[test]
fn a_rail_stops_at_the_engines_limit() {
    let mut studio = studio_over("$: note(\"c3 e3\").s(\"supersaw\").unison(16)");
    open_knobs(&mut studio);
    studio.press(KeyCode::End, KeyModifiers::NONE);
    studio.chord("ctrl+s");
    studio.settle();
    assert!(
        studio.score().contains("unison(32)"),
        "the voice's own ceiling:\n{}",
        studio.score()
    );
    assert_eq!(studio.errors(), None, "a score the engine plays");
    studio.pump_until(
        std::time::Duration::from_secs(5),
        "the update plays",
        |studio| studio.is_playing(),
    );
}

/// A drag keeps the rail it pressed, the way the score's own sliders keep
/// theirs: the pointer can leave the column and cross the score and other
/// rows, and the rail follows its column, held at its ends. The far left
/// is the off stop.
#[test]
fn a_drag_keeps_its_rail_wherever_the_pointer_goes() {
    let mut studio = studio_over("$: note(\"c3\").s(\"sine\").set({ pan: 0.5, cutoff: 800 })");
    open_knobs(&mut studio);
    let rows = studio.rows();
    let column = column_text(&rows);
    let label = column
        .iter()
        .position(|row| row.contains("pan") && row.contains("0.5"))
        .unwrap_or_else(|| panic!("the pan rail:\n{}", column.join("\n")));
    let y = label as u16 + 1;
    let width = rows[0].chars().count() as u16;
    let rail = rows[y as usize]
        .chars()
        .enumerate()
        .skip(width as usize - 26)
        .find(|(_, glyph)| matches!(glyph, '·' | '─' | '█'))
        .map(|(x, _)| x as u16)
        .expect("the rail's cells");
    let mouse = |studio: &mut Hermetic, kind, x, y| studio.mouse(kind, x, y, KeyModifiers::NONE);

    mouse(
        &mut studio,
        MouseEventKind::Down(MouseButton::Left),
        rail + 10,
        y,
    );
    mouse(&mut studio, MouseEventKind::Drag(MouseButton::Left), 0, 2);
    assert!(
        !studio.score().contains("pan"),
        "far left, over the score, is the off stop:\n{}",
        studio.score()
    );
    mouse(
        &mut studio,
        MouseEventKind::Drag(MouseButton::Left),
        width - 1,
        30,
    );
    assert!(
        studio.score().contains("pan: 1,"),
        "past the screen's right edge is the top:\n{}",
        studio.score()
    );
    mouse(
        &mut studio,
        MouseEventKind::Up(MouseButton::Left),
        width - 1,
        0,
    );
    assert!(studio.score().contains("pan: 1,"), "{}", studio.score());
    assert!(
        studio.score().contains("cutoff: 800"),
        "the other rail stays where it was:\n{}",
        studio.score()
    );
}

/// The column follows the caret: the same file with another call moves the
/// rails to it, and back, without reopening anything. Its title names the
/// call whoever has the keys, and a positional number goes by the name the
/// reference gives it.
#[test]
fn the_column_follows_the_caret_between_calls() {
    let mut studio = studio_over(
        "$: note(\"c3\").s(\"sine\").set({ cutoff: 800 })\n$: note(\"e3\").s(\"sine\").hpf(300)",
    );
    open_knobs(&mut studio);
    row_containing(&studio.rows(), "knobs · hpf");
    assert!(
        !column_text(&studio.rows())
            .iter()
            .any(|row| row.contains("#0")),
        "the argument goes by its name:\n{}",
        column_text(&studio.rows()).join("\n")
    );

    studio.press(KeyCode::Esc, KeyModifiers::NONE);
    row_containing(&column_text(&studio.rows()), "knobs · hpf");
    studio.press(KeyCode::Up, KeyModifiers::NONE);
    row_containing(&column_text(&studio.rows()), "knobs · set");
    row_containing(&column_text(&studio.rows()), "800");
    studio.press(KeyCode::Down, KeyModifiers::NONE);
    row_containing(&column_text(&studio.rows()), "300");
}

/// A call with no numbers shows a placeholder under its title.
#[test]
fn a_call_with_no_numbers_shows_a_placeholder() {
    let mut studio = studio_over("$: note(\"c3 e3\")");
    open_knobs(&mut studio);
    let column = column_text(&studio.rows());
    row_containing(&column, "knobs · note");
    row_containing(&column, "- empty -");
}

/// ^⇧K opens the column with the keyboard on it, and closes it again, on a
/// terminal that tells ^⇧K from ^K.
#[test]
fn ctrl_shift_k_opens_and_closes_the_column() {
    let mut studio =
        rustel_studio_e2e::hermetic_with(rustel_studio::editor::KeyboardCapabilities::enhanced());
    studio.settle();
    studio.chord("ctrl+shift+k");
    assert_eq!(studio.focus(), Some(PanelKind::Knobs));
    let column = |studio: &mut Hermetic| {
        studio
            .rows()
            .iter()
            .any(|row| row.contains("put the caret in a call"))
    };
    assert!(column(&mut studio), "the column is up");
    studio.chord("ctrl+shift+k");
    assert_eq!(studio.focus(), None, "the keyboard went back to the score");
    assert_eq!(studio.status(), "knobs hidden");
    assert!(!column(&mut studio), "the column closed");
}

/// The footer's second row names the call's own keys: on a plugin call,
/// `a` to add a knob and `r` to get the suggested list back.
#[test]
fn a_plugin_call_names_its_list_keys() {
    let mut studio = studio_over("$: note(\"c3\").s(\"sine\").vst(\"Some FX\", { mix: 0.5 })");
    open_knobs(&mut studio);
    let column = column_text(&studio.rows());
    assert!(
        column
            .iter()
            .any(|row| row.contains("a add · r reset list")),
        "the call's keys:\n{}",
        column.join("\n")
    );
}

/// The fixture plugin and a preset file of its own, as the only folders of
/// the process. The plugin is loaded, for its presets read through the
/// class its load gives it.
fn fixture_with_presets() -> (tempfile::TempDir, tempfile::TempDir) {
    let folder = tempfile::tempdir().expect("plugin folder");
    let presets = tempfile::tempdir().expect("preset folder");
    let of_fixture = presets.path().join(rustel_vst3_fixture::NAME);
    std::fs::create_dir_all(&of_fixture).expect("preset folder");
    std::fs::write(
        of_fixture.join("Dark Bass.vstpreset"),
        rustel_vst3_fixture::preset(0.5, 0.0),
    )
    .expect("preset file");
    let plugins = folder.path().join("plugins");
    rustel_vst3_fixture::install(&plugins);
    let host = rustel_runtime::vst::host();
    host.set_preset_folder(presets.path().to_path_buf());
    rustel_runtime::vst::pin_standard_folders(vec![plugins]);
    host.resolve(rustel_vst3_fixture::NAME, true);
    host.wait_idle();
    // The first ask of the presets arms the read of the root; the second
    // sees its end.
    host.presets(rustel_vst3_fixture::NAME);
    host.wait_idle();
    (folder, presets)
}

/// The presets of a plugin call sit under the rails of the column, closed
/// until → opens them: End reaches the heading, the names walk under it,
/// and Enter - and a click - write the preset into the call, so the score
/// plays it. A pick of another name replaces the one held.
#[test]
fn the_presets_of_a_plugin_call_write_the_score() {
    // The studio first: its own start pins no plugin folder, and a pin
    // after it is the one the host keeps.
    let mut studio = studio_over("$: s(\"bd\").vst(\"rustel fixture\", { gain: 1 })");
    let (_folder, _presets) = fixture_with_presets();
    open_knobs(&mut studio);
    // The host reads the plugin folders and the preset folders on its own
    // thread; the section shows once the names are here.
    studio.pump_until(
        std::time::Duration::from_secs(20),
        "the presets section",
        |studio| studio.rows().iter().any(|row| row.contains("▸ presets")),
    );
    let column = column_text(&studio.rows());
    assert!(
        column
            .iter()
            .any(|row| row.contains("gain") && row.contains("1")),
        "the gain rail:\n{}",
        column.join("\n")
    );
    row_containing(&column, "presets");
    row_containing(&column, "1");

    // ↓ walks to the heading under the rails - its hint says what → does -
    // → opens it, and ↓ walks to the name. Enter writes the preset into
    // the call.
    for _ in 0..12 {
        if studio
            .rows()
            .iter()
            .any(|row| row.contains("opens the presets"))
        {
            break;
        }
        studio.press(KeyCode::Down, KeyModifiers::NONE);
        studio.settle();
    }
    row_containing(&studio.rows(), "opens the presets");
    studio.press(KeyCode::Right, KeyModifiers::NONE);
    studio.settle();
    let column = column_text(&studio.rows());
    row_containing(&column, "▾ presets");
    row_containing(&column, "Dark Bass");
    studio.press(KeyCode::Down, KeyModifiers::NONE);
    studio.press(KeyCode::Enter, KeyModifiers::NONE);
    studio.settle();
    assert!(
        studio.score().contains("preset: \"Dark Bass\""),
        "Enter wrote the preset:\n{}",
        studio.score()
    );

    // A click on a name writes it too, and a preset the call holds gives
    // way to the one picked.
    let rows = studio.rows();
    let at = rows
        .iter()
        .position(|row| row.contains("Dark Bass"))
        .unwrap_or_else(|| panic!("the preset row:\n{}", rows.join("\n")));
    let x = rows[0].chars().count() as u16 - 10;
    studio.mouse(
        MouseEventKind::Down(MouseButton::Left),
        x,
        at as u16,
        KeyModifiers::NONE,
    );
    studio.mouse(
        MouseEventKind::Up(MouseButton::Left),
        x,
        at as u16,
        KeyModifiers::NONE,
    );
    studio.settle();
    assert_eq!(
        studio.score().matches("preset:").count(),
        1,
        "the click kept one preset member:\n{}",
        studio.score()
    );

    // ← closes the section, and the heading keeps its row under the rails.
    studio.press(KeyCode::Left, KeyModifiers::NONE);
    studio.settle();
    let column = column_text(&studio.rows());
    row_containing(&column, "▸ presets");
    assert!(
        !column.iter().any(|row| row.contains("Dark Bass")),
        "the names went with the fold:\n{}",
        column.join("\n")
    );
}

/// Locate a rail in the knobs column by its label: returns `(start_x, end_x, y)`
/// for its rail cells on screen.
fn rail_geometry(studio: &mut Hermetic, label: &str) -> (u16, u16, u16) {
    let rows = studio.rows();
    let column = column_text(&rows);
    let label_row = column
        .iter()
        .position(|row| {
            let trimmed = row.trim_start_matches(['│', ' ']);
            trimmed.starts_with(label)
                && trimmed
                    .get(label.len()..)
                    .is_some_and(|rest| rest.starts_with(' '))
        })
        .unwrap_or_else(|| panic!("rail for {label:?}:\n{}", column.join("\n")));
    let y = label_row as u16 + 1;
    let width = rows[0].chars().count() as u16;
    let start_x = rows[y as usize]
        .chars()
        .enumerate()
        .skip(width as usize - 26)
        .find(|(_, glyph)| matches!(glyph, '·' | '─' | '╌' | '█'))
        .map(|(x, _)| x as u16)
        .unwrap_or_else(|| panic!("rail start for {label:?}:\n{}", column.join("\n")));
    let end_x = rows[y as usize]
        .chars()
        .enumerate()
        .skip(width as usize - 26)
        .filter(|(_, glyph)| matches!(glyph, '·' | '─' | '╌' | '█'))
        .map(|(x, _)| x as u16)
        .last()
        .expect("rail end");
    (start_x, end_x, y)
}

/// Inspect a rail row in the knobs column: returns `true` when the rail is live
/// (solid `─`), `false` when it waits for an update (dashed `╌`). Also asserts
/// that the label row never renders the removed `"not live"` text tag.
fn rail_is_live(studio: &mut Hermetic, label: &str) -> bool {
    let rows = studio.rows();
    let column = column_text(&rows);
    let label_row = column
        .iter()
        .position(|row| {
            let trimmed = row.trim_start_matches(['│', ' ']);
            trimmed.starts_with(label)
                && trimmed
                    .get(label.len()..)
                    .is_some_and(|rest| rest.starts_with(' '))
        })
        .unwrap_or_else(|| panic!("rail for {label:?}:\n{}", column.join("\n")));
    assert!(
        !column[label_row].contains("not live"),
        "the label row must not carry an inline 'not live' tag:\n{}",
        column[label_row]
    );
    let rail = &column[label_row + 1];
    let solid = rail.contains('─');
    let dashed = rail.contains('╌');
    assert!(
        solid ^ dashed,
        "rail for {label:?} should be strictly solid or dashed:\n{}",
        column.join("\n")
    );
    solid
}

/// Drag a rail across several horizontal positions, pumping between moves so
/// real worker layouts can land mid-gesture just as they do during live use.
/// When `pause_mid_drag` is true, waits briefly mid-drag so the worker's
/// reinstall layout lands before the drag continues.
fn drag_rail(studio: &mut Hermetic, label: &str, fractions: &[f64], pause_mid_drag: bool) {
    let (start_x, end_x, y) = rail_geometry(studio, label);
    let span = f64::from(end_x.saturating_sub(start_x + 1).max(1));
    let x_at = |frac: f64| start_x + 1 + (frac.clamp(0.0, 1.0) * span).round() as u16;
    let first = x_at(fractions[0]);
    studio.mouse(
        MouseEventKind::Down(MouseButton::Left),
        first,
        y,
        KeyModifiers::NONE,
    );
    let mid = fractions.len() / 2;
    for (step, &frac) in fractions[1..].iter().enumerate() {
        if pause_mid_drag && step + 1 == mid {
            studio.settle();
        } else {
            studio.pump();
        }
        studio.mouse(
            MouseEventKind::Drag(MouseButton::Left),
            x_at(frac),
            y,
            KeyModifiers::NONE,
        );
    }
    let last = x_at(*fractions.last().expect("at least one drag point"));
    studio.mouse(
        MouseEventKind::Up(MouseButton::Left),
        last,
        y,
        KeyModifiers::NONE,
    );
}

/// Undo and redo bring back the text that plays, so the rail stays live: after
/// a typed edit, and after a move of the rail itself.
#[test]
fn a_rail_stays_live_through_undo_and_redo() {
    let mut studio = studio_over("$: note(\"c3 e3 g3\").s(\"sawtooth\").pan(0.5)");
    open_knobs(&mut studio);
    studio.press(KeyCode::Esc, KeyModifiers::NONE);
    studio.settle();
    assert!(rail_is_live(&mut studio, "pan"));

    studio.press(KeyCode::Backspace, KeyModifiers::NONE);
    studio.settle();
    assert!(studio.score().contains("pan(0.)"), "{}", studio.score());
    studio.chord("ctrl+z");
    studio.settle();
    assert!(studio.score().contains("pan(0.5)"), "{}", studio.score());
    assert!(rail_is_live(&mut studio, "pan"), "after a typed edit");

    drag_rail(&mut studio, "pan", &[0.5, 0.8], false);
    studio.settle();
    let moved = studio.score();
    assert!(!moved.contains("pan(0.5)"), "{moved}");
    for (chord, live_text) in [("ctrl+z", None), ("ctrl+y", Some(&moved))] {
        studio.chord(chord);
        studio.settle();
        match live_text {
            Some(text) => assert_eq!(&studio.score(), text),
            None => assert!(studio.score().contains("pan(0.5)"), "{}", studio.score()),
        }
        assert!(rail_is_live(&mut studio, "pan"), "after {chord}");
    }
}

/// Real-engine regression for issue #364: a multiline vsti + vst chain ending
/// in `._pianoroll()` with auto-evaluate off must keep every knob live across
/// multi-step mouse drags, rapid multi-knob switches, length-changing edits,
/// and unevaluated edits to sibling entries, without showing `"not live"`.
#[test]
fn live_knobs_stay_live_on_a_vst_chain_with_pianoroll_and_rapid_drags() {
    let mut studio = hermetic();
    let (_folder, _presets) = fixture_with_presets();
    let score = concat!(
        "setcpm(120/4)\n",
        "$: note(\"c3 e3 g3 b3\")\n",
        ".vsti(\"Rustel Fixture Tone\", { gain: 0.702, brightness: 0.478 })\n",
        ".vst(\"Rustel Fixture\", { gain: 0.372, beatgate: 0.46, delay: 0.348 })\n",
        "._pianoroll()",
    );
    studio.chord("ctrl+a");
    studio.paste(score);
    studio.chord("ctrl+s");
    studio.pump_until(
        std::time::Duration::from_secs(20),
        "the vst score plays",
        |studio| studio.is_playing(),
    );
    studio.settle();
    assert_eq!(studio.errors(), None, "score plays cleanly");

    // Caret starts at end of `._pianoroll()`: move up one line into `.vst(...)`.
    studio.press(KeyCode::Up, KeyModifiers::NONE);
    studio.press(KeyCode::Left, KeyModifiers::NONE);
    studio.press(KeyCode::Left, KeyModifiers::NONE);
    open_knobs(&mut studio);
    studio.pump_until(
        std::time::Duration::from_secs(20),
        "plugin knobs loaded",
        |studio| {
            let col = column_text(&studio.rows());
            col.iter().any(|r| r.contains("knobs · vst"))
                && col
                    .iter()
                    .any(|r| r.contains("delay") && r.contains("0.348"))
        },
    );

    for label in ["gain", "beatgate", "delay"] {
        assert!(
            rail_is_live(&mut studio, label),
            "{label} should start live:\n{}",
            column_text(&studio.rows()).join("\n")
        );
    }

    // Multi-step mouse drag on `delay` with a mid-drag settle so the real
    // worker's reinstall layout lands right in the middle of the drag gesture.
    drag_rail(&mut studio, "delay", &[0.45, 0.62, 0.50, 0.78], true);
    studio.settle();
    assert!(
        !studio.score().contains("delay: 0.348"),
        "delay updated in score:\n{}",
        studio.score()
    );
    assert!(
        !studio.status().contains("plays after an update"),
        "delay drag stayed live: {}",
        studio.status()
    );
    for label in ["gain", "beatgate", "delay"] {
        assert!(
            rail_is_live(&mut studio, label),
            "{label} should stay live after dragging delay:\n{}",
            column_text(&studio.rows()).join("\n")
        );
    }

    // Rapidly drag the first key (`gain`, changing literal length) and
    // immediately drag `beatgate` before waiting for `gain`'s reinstall.
    drag_rail(&mut studio, "gain", &[1.0, 0.25, 0.5], false);
    drag_rail(&mut studio, "beatgate", &[0.2, 0.7, 0.4], false);
    studio.settle();
    for label in ["gain", "beatgate", "delay"] {
        assert!(
            rail_is_live(&mut studio, label),
            "{label} should stay live after rapid multi-knob drags:\n{}",
            column_text(&studio.rows()).join("\n")
        );
    }

    // Drag `delay` again after `gain` shrank to prove its slider span followed.
    let before = studio.score();
    drag_rail(&mut studio, "delay", &[0.22, 0.66], false);
    studio.settle();
    assert_ne!(studio.score(), before, "delay moved again");
    assert!(
        !studio.status().contains("plays after an update"),
        "second delay drag stayed live: {}",
        studio.status()
    );
    assert!(rail_is_live(&mut studio, "delay"));

    // Move caret up into `.vsti("Rustel Fixture Tone", ...)` and verify both
    // its knobs stay live across drags too.
    studio.press(KeyCode::Esc, KeyModifiers::NONE);
    studio.press(KeyCode::Up, KeyModifiers::NONE);
    studio.settle();
    studio.pump_until(
        std::time::Duration::from_secs(10),
        "vsti knobs shown",
        |studio| {
            column_text(&studio.rows())
                .iter()
                .any(|r| r.contains("brightness"))
        },
    );
    drag_rail(&mut studio, "gain", &[0.5, 0.35], true);
    drag_rail(&mut studio, "brightness", &[0.8, 0.3], false);
    studio.settle();
    for label in ["gain", "brightness"] {
        assert!(
            rail_is_live(&mut studio, label),
            "vsti {label} should stay live:\n{}",
            column_text(&studio.rows()).join("\n")
        );
    }

    // Manually edit one sibling parameter (`gain` in `.vst(...)`) without
    // pressing Ctrl+S: `gain` should draw dashed (no `"not live"` text), while
    // untouched siblings (`beatgate`, `delay`) stay solid and live.
    studio.press(KeyCode::Esc, KeyModifiers::NONE);
    studio.press(KeyCode::Down, KeyModifiers::NONE);
    studio.press(KeyCode::Home, KeyModifiers::NONE);
    // Advance caret to the value after `gain: ` and type an extra digit.
    let line = studio
        .score()
        .lines()
        .find(|line| line.contains("Rustel Fixture\","))
        .expect("vst line")
        .to_owned();
    let gain_val_col = line.find("gain: ").expect("gain") + "gain: ".len();
    for _ in 0..gain_val_col {
        studio.press(KeyCode::Right, KeyModifiers::NONE);
    }
    studio.type_text("0");
    studio.settle();
    assert!(
        !rail_is_live(&mut studio, "gain"),
        "manually edited sibling waits (dashed rail, no 'not live' tag)"
    );
    assert!(
        rail_is_live(&mut studio, "beatgate"),
        "untouched sibling stays live:\n{}",
        column_text(&studio.rows()).join("\n")
    );
    assert!(
        rail_is_live(&mut studio, "delay"),
        "untouched later sibling stays live:\n{}",
        column_text(&studio.rows()).join("\n")
    );
    assert_eq!(studio.errors(), None);
}

/// Real-engine regression with quantised launch (`2 cycles`) enabled:
/// making a knob live bypasses launch quantisation, dragging an already-live
/// knob during an armed quantised countdown preserves the dragged value when
/// the launch lands, and the knob remains live afterward.
#[test]
fn live_knobs_survive_quantised_updates_and_countdown_drags() {
    let mut studio = hermetic();
    // Turn on 2-cycle launch quantisation via Settings (`off` -> `beat` -> `cycle` -> `2 cycles`).
    studio.chord("ctrl+o");
    for _ in 0..30 {
        if studio.rows().iter().any(|row| row.contains("▸ launch on")) {
            break;
        }
        studio.press(KeyCode::Down, KeyModifiers::NONE);
    }
    for _ in 0..6 {
        if studio
            .rows()
            .iter()
            .any(|row| row.contains("▸ launch on") && row.contains("2 cycles"))
        {
            break;
        }
        studio.press(KeyCode::Right, KeyModifiers::NONE);
    }
    assert!(
        studio
            .rows()
            .iter()
            .any(|row| row.contains("▸ launch on") && row.contains("2 cycles")),
        "launch on set to 2 cycles:\n{}",
        studio.rows().join("\n")
    );
    studio.press(KeyCode::Esc, KeyModifiers::NONE);
    studio.settle();

    let score = "setcpm(60)\n$: note(\"c3 e3\").s(\"sine\").lpf(4000).gain(0.5)\n._pianoroll()";
    studio.chord("ctrl+a");
    studio.paste(score);
    studio.chord("ctrl+s");
    studio.pump_until(
        std::time::Duration::from_secs(10),
        "score starts playing",
        |studio| studio.is_playing(),
    );
    studio.settle();

    // Place caret inside `.lpf(4000)`.
    studio.press(KeyCode::Up, KeyModifiers::NONE);
    studio.press(KeyCode::Home, KeyModifiers::NONE);
    let line = studio
        .score()
        .lines()
        .find(|line| line.contains(".lpf(4000)"))
        .expect("lpf line")
        .to_owned();
    let lpf_col = line.find("4000").expect("4000");
    for _ in 0..lpf_col {
        studio.press(KeyCode::Right, KeyModifiers::NONE);
    }
    open_knobs(&mut studio);
    studio.settle();
    assert!(rail_is_live(&mut studio, "frequency"));

    // First drag makes `lpf` live in-place despite launch quantisation.
    drag_rail(&mut studio, "frequency", &[0.3, 0.55], true);
    studio.settle();
    assert!(
        rail_is_live(&mut studio, "frequency"),
        "lpf stays live under quantised launch:\n{}",
        column_text(&studio.rows()).join("\n")
    );
    assert!(!studio.score().contains("lpf(4000)"));

    // Edit the score (`e3` -> `g3`) and press Ctrl+S to arm a quantised launch,
    // then immediately drag `lpf` while the launch is armed.
    studio.press(KeyCode::Esc, KeyModifiers::NONE);
    studio.press(KeyCode::Home, KeyModifiers::NONE);
    let e3_col = studio
        .score()
        .lines()
        .find(|line| line.contains("c3 e3"))
        .expect("note line")
        .find("e3")
        .expect("e3");
    for _ in 0..e3_col {
        studio.press(KeyCode::Right, KeyModifiers::NONE);
    }
    studio.press(KeyCode::Delete, KeyModifiers::NONE);
    studio.type_text("g");
    // Move caret back into `.lpf(...)` before pressing Ctrl+S.
    let updated_line = studio
        .score()
        .lines()
        .find(|line| line.contains(".lpf("))
        .expect("lpf line")
        .to_owned();
    let lpf_now = updated_line.find(".lpf(").expect("lpf") + 5;
    studio.press(KeyCode::Home, KeyModifiers::NONE);
    for _ in 0..lpf_now {
        studio.press(KeyCode::Right, KeyModifiers::NONE);
    }
    studio.chord("ctrl+s");
    studio.pump_until(
        std::time::Duration::from_secs(2),
        "quantised update armed before countdown drag",
        |studio| {
            studio
                .rows()
                .iter()
                .take(3)
                .any(|row| row.contains(" in ") || row.contains('»'))
        },
    );
    // Drag `frequency` while the quantised update is armed.
    drag_rail(&mut studio, "frequency", &[0.75, 0.85], false);
    let after_countdown_drag = studio.score();

    // Wait for the 2-cycle quantised launch to land (<= 2s at 60 cpm).
    studio.pump_until(
        std::time::Duration::from_secs(8),
        "quantised launch settles",
        |studio| {
            !studio.rows().iter().take(3).any(|row| row.contains(" in "))
                && !studio.status().contains("evaluating")
        },
    );
    studio.settle();

    assert_eq!(
        studio.score(),
        after_countdown_drag,
        "countdown drag value stays intact"
    );
    assert!(
        rail_is_live(&mut studio, "frequency"),
        "lpf remains live after quantised launch lands:\n{}",
        column_text(&studio.rows()).join("\n")
    );
    // One more drag confirms it still moves live cleanly.
    drag_rail(&mut studio, "frequency", &[0.4, 0.25], false);
    studio.settle();
    assert!(
        !studio.status().contains("plays after an update"),
        "post-launch drag stayed live: {}",
        studio.status()
    );
    assert!(rail_is_live(&mut studio, "frequency"));
    assert_eq!(studio.errors(), None);
}
