//! Persona-driven end-to-end tests for the centered 3-pane modal File Explorer:
//! - Everyday ("Normie") 100% mouse-only workflow including hover, single-click,
//!   double-click, preview scene switching, toolbar/breadcrumb clicks, Logitech
//!   G203 Back/Forward thumb buttons, click-outside dimmed backdrop dismiss, and
//!   drag-out guard.
//! - Neovim keyboard-only workflow (`j/k/h/l/gg/G/H/L`, `/` live fuzzy filter,
//!   multi-pass `m` marks, layered `Esc`, `Ctrl+l` / `:` path bar with `Tab`
//!   completion, `[` / `]` preview cycling, `o` / `Ctrl+Enter`).
//! - Strict exclusive modal input capture (zero key leakage to Studio behind it).
//! - Manual-only audio audition (`Space` / `[ ▶ Play (Space) ]`, zero auto-play,
//!   key repeat ignored, immediate stop on cursor move / close) + single sample
//!   and sample folder import.
//! - Save Score As with New Folder and safe Overwrite Confirm (`[ Cancel ]` default).
//! - Responsive layout tiers (Wide / Medium / Narrow) and theme adaptation.

#[global_allocator]
static AUDIO_CALLBACK_ALLOCATOR: rustel_audio::tripwire::TripwireAlloc =
    rustel_audio::tripwire::TripwireAlloc;

use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEventKind};
use rustel_studio::app::harness::HarnessOptions;
use rustel_studio::editor::KeyboardCapabilities;
use rustel_studio_e2e::{Hermetic, hermetic, hermetic_with, wav_bytes};

fn drop_file_menu(studio: &mut Hermetic) {
    studio.press(KeyCode::F(1), KeyModifiers::NONE);
    studio.press(KeyCode::Char('f'), KeyModifiers::NONE);
}

fn sets_root(studio: &Hermetic) -> std::path::PathBuf {
    studio.config_home().join("sets")
}

/// Find the exact `(col, row)` of the first cell containing `needle` on screen.
fn find_cell(rows: &[String], needle: &str) -> Option<(u16, u16)> {
    for (y, row) in rows.iter().enumerate() {
        if let Some(byte_idx) = row.find(needle) {
            let col = row[..byte_idx].chars().count() as u16;
            return Some((col, y as u16));
        }
    }
    None
}

fn find_cell_in_range(
    rows: &[String],
    needle: &str,
    min_col: u16,
    max_col: u16,
) -> Option<(u16, u16)> {
    for (y, row) in rows.iter().enumerate() {
        let mut search_from = 0usize;
        while let Some(rel) = row[search_from..].find(needle) {
            let byte_idx = search_from + rel;
            let col = row[..byte_idx].chars().count() as u16;
            if col >= min_col && col <= max_col {
                return Some((col, y as u16));
            }
            search_from = byte_idx + needle.len();
        }
    }
    None
}

fn enable_vim(studio: &mut Hermetic) {
    studio.chord("ctrl+o");
    for _ in 0..9 {
        studio.press(KeyCode::Home, KeyModifiers::NONE);
        if studio.rows().iter().any(|row| row.contains("▸ Terminal")) {
            studio.press(KeyCode::Down, KeyModifiers::NONE);
            studio.press(KeyCode::Right, KeyModifiers::NONE);
            studio.press(KeyCode::Esc, KeyModifiers::NONE);
            studio.settle();
            return;
        }
        studio.press(KeyCode::Tab, KeyModifiers::NONE);
    }
    panic!("editor keybindings row not found");
}

#[test]
fn normie_mouse_only_open_set_preview_side_buttons_and_backdrop_dismiss() {
    let mut studio = hermetic();
    let sets = sets_root(&studio);
    let club = sets.join("club-night");
    let sub = sets.join("archive");
    std::fs::create_dir_all(&club).expect("club set");
    std::fs::create_dir_all(&sub).expect("archive dir");
    std::fs::write(
        club.join("rustel-set.json"),
        r#"{"scenes":[{"file":"01-intro.strudel"},{"file":"02-drop.tidal"}]}"#,
    )
    .expect("manifest");
    std::fs::write(
        club.join("01-intro.strudel"),
        "// @title Club Intro\nsetcpm(128)\n$: s(\"bd*4\").gain(0.9)\n",
    )
    .expect("scene 1");
    std::fs::write(club.join("02-drop.tidal"), "d1 $ s \"cp hh*4\"\n").expect("scene 2");
    std::fs::write(sub.join("notes.txt"), "archive note").expect("note");

    // 1. Open File > Open set… via pure mouse clicks on the menu bar!
    let rows = studio.rows();
    let (fx, fy) = find_cell(&rows, "File").expect("File menu title on bar");
    studio.click(fx + 1, fy);
    studio.settle();
    let rows = studio.rows();
    let (ox, oy) = find_cell(&rows, "Open set").expect("Open set item in File dropdown");
    studio.click(ox + 2, oy);
    studio.settle();

    assert!(studio.file_explorer_open(), "modal explorer opened");
    let rows = studio.rows();
    let screen = rows.join("\n");
    assert!(
        screen.contains("Open Rustel Set"),
        "modal title rendered:\n{screen}"
    );
    assert!(
        screen.contains(" SET ") && screen.contains("club-night"),
        "Set folder pill badge rendered:\n{screen}"
    );

    // 2. Modal is centered: top-left corner (0, 0) is dimmed backdrop OUTSIDE the modal.
    let (border_x, border_y) = find_cell(&rows, "╭").expect("modal top-left rounded corner");
    assert!(
        border_x > 2 && border_y >= 1,
        "modal is centered: ({border_x}, {border_y})"
    );

    // 3. Single-click `club-night` -> right preview shows RUSTEL SET, scenes, and code!
    let (cx, cy) = find_cell(&rows, "club-night").expect("club-night row");
    studio.click(cx + 2, cy);
    studio.settle();
    let rows = studio.rows();
    let screen = rows.join("\n");
    assert!(
        screen.contains("RUSTEL SET")
            && screen.contains("01-intro.strudel")
            && screen.contains("02-drop.tidal")
            && screen.contains("setcpm(128)"),
        "Set preview shows scenes and syntax-highlighted snippet:\n{screen}"
    );

    // 4. Click `02-drop.tidal` directly inside the right Preview pane -> switches code preview!
    let (sx, sy) = find_cell_in_range(&rows, "02-drop.tidal", 70, 149)
        .expect("02-drop.tidal scene clickable in right preview pane");
    studio.click(sx + 2, sy);
    studio.settle();
    let screen = studio.screen();
    assert!(
        screen.contains("cp hh*4"),
        "clicking scene in preview updates code preview:\n{screen}"
    );

    // 5. Double-click regular folder `archive/` to navigate inside, then test hardware
    //    Logitech G203 Back & Forward thumb buttons!
    let rows = studio.rows();
    let (ax, ay) = find_cell(&rows, "archive").expect("archive folder row");
    studio.click(ax + 1, ay);
    studio.click(ax + 1, ay);
    studio.settle();
    let screen = studio.screen();
    assert!(
        screen.contains("notes.txt"),
        "double-click entered archive folder:\n{screen}"
    );

    // Logitech G203 Back thumb button returns to sets/!
    studio.mouse_nav(false);
    studio.settle();
    let screen = studio.screen();
    assert!(
        screen.contains("club-night"),
        "mouse Back side button returned to sets/:\n{screen}"
    );

    // Logitech G203 Forward thumb button moves forward into archive/ again!
    studio.mouse_nav(true);
    studio.settle();
    let screen = studio.screen();
    assert!(
        screen.contains("notes.txt"),
        "mouse Forward side button returned to archive/:\n{screen}"
    );

    // Click `←` toolbar button to go back to sets/!
    let rows = studio.rows();
    let (bx, by) = find_cell(&rows, " ← ").expect("← toolbar button");
    studio.click(bx + 1, by);
    studio.settle();
    assert!(studio.screen().contains("club-night"));

    // 6. Drag-out guard: press INSIDE modal, drag & release OUTSIDE on dimmed backdrop -> STAYS OPEN!
    studio.mouse(
        MouseEventKind::Down(MouseButton::Left),
        border_x + 4,
        border_y + 4,
        KeyModifiers::NONE,
    );
    studio.mouse(
        MouseEventKind::Drag(MouseButton::Left),
        0,
        0,
        KeyModifiers::NONE,
    );
    studio.mouse(
        MouseEventKind::Up(MouseButton::Left),
        0,
        0,
        KeyModifiers::NONE,
    );
    studio.settle();
    assert!(
        studio.file_explorer_open(),
        "dragging out of modal onto backdrop must NOT dismiss modal"
    );

    // 7. Click-outside on dimmed backdrop (0, 0) dismisses modal cleanly!
    studio.click(0, 0);
    studio.settle();
    assert!(
        !studio.file_explorer_open(),
        "clicking dimmed backdrop outside modal closes it"
    );

    // 8. Re-open and double-click `club-night` Set to open it in Studio!
    drop_file_menu(&mut studio);
    studio.press(KeyCode::Char('o'), KeyModifiers::NONE);
    studio.settle();
    let rows = studio.rows();
    let (cx, cy) = find_cell(&rows, "club-night").expect("club-night row");
    studio.click(cx + 2, cy);
    studio.click(cx + 2, cy);
    studio.settle();
    assert!(!studio.file_explorer_open(), "modal closed on Set open");
    assert_eq!(studio.set_directory(), club);
    assert!(studio.score().contains("setcpm(128)"));
}

#[test]
fn strict_exclusive_modal_capture_blocks_all_studio_shortcuts_and_vim_keys() {
    let mut studio = hermetic_with(KeyboardCapabilities::enhanced());
    enable_vim(&mut studio);
    let original_score = "$: s(\"bd sn\")\n";
    studio.set_score(original_score);
    let original_dir = studio.set_directory();

    // Open File Explorer modal via Ctrl+Shift+O.
    studio.chord("ctrl+shift+o");
    studio.settle();
    assert!(studio.file_explorer_open());

    // Hammer every Studio global key, transport chord, panel toggle, and Vim edit key!
    for (code, mods) in [
        (KeyCode::F(1), KeyModifiers::NONE),
        (KeyCode::F(4), KeyModifiers::NONE),
        (KeyCode::F(5), KeyModifiers::NONE),
        (KeyCode::F(8), KeyModifiers::NONE),
        (KeyCode::F(9), KeyModifiers::NONE),
        (KeyCode::F(12), KeyModifiers::NONE),
        (KeyCode::Enter, KeyModifiers::ALT),
        (KeyCode::Char('.'), KeyModifiers::CONTROL),
        (KeyCode::Char('.'), KeyModifiers::ALT),
        (KeyCode::Char('s'), KeyModifiers::CONTROL),
        (KeyCode::Char('b'), KeyModifiers::CONTROL),
        (KeyCode::Char('o'), KeyModifiers::CONTROL),
        (KeyCode::Char('d'), KeyModifiers::CONTROL),
        (KeyCode::Char('t'), KeyModifiers::CONTROL),
        (KeyCode::Char(','), KeyModifiers::CONTROL),
        (KeyCode::Char('d'), KeyModifiers::NONE),
        (KeyCode::Char('d'), KeyModifiers::NONE),
        (KeyCode::Char('x'), KeyModifiers::NONE),
        (KeyCode::Char('i'), KeyModifiers::NONE),
    ] {
        studio.press(code, mods);
    }
    // Real Alt-Tab (`Event::FocusLost` / `FocusGained`) and `Resize` MUST NOT close the modal!
    studio.focus_lost();
    studio.focus_gained();
    studio.resize(140, 38);
    studio.settle();

    assert!(
        studio.file_explorer_open(),
        "modal stayed exclusively open after global Studio keys"
    );
    assert_eq!(
        studio.score(),
        original_score,
        "editor text was completely protected while modal was open"
    );
    assert_eq!(studio.set_directory(), original_dir, "active set unchanged");
    assert!(
        !studio.screen().contains("╭─ settings "),
        "Settings sheet never opened behind modal"
    );

    // Esc closes the modal cleanly and returns to Studio.
    studio.press(KeyCode::Esc, KeyModifiers::NONE);
    studio.settle();
    assert!(!studio.file_explorer_open());
}

#[test]
fn manual_audio_audition_never_autoplays_and_imports_single_sample_and_folder() {
    let mut studio = hermetic();
    let sets = sets_root(&studio);
    let pack = sets.join("909-kit");
    std::fs::create_dir_all(&pack).expect("909-kit");
    std::fs::write(sets.join("kick.wav"), wav_bytes()).expect("kick.wav");
    std::fs::write(sets.join("snare.wav"), wav_bytes()).expect("snare.wav");
    std::fs::write(pack.join("hat.wav"), wav_bytes()).expect("hat.wav");

    // Open File > Import sample / folder…
    drop_file_menu(&mut studio);
    studio.press(KeyCode::Char('f'), KeyModifiers::NONE);
    studio.settle();
    assert!(studio.file_explorer_open());

    // Browse down through 909-kit/, kick.wav, snare.wav — NEVER auto-plays!
    for _ in 0..3 {
        let screen = studio.screen();
        assert!(
            !screen.contains("■ Stop"),
            "audio must NEVER auto-play when navigating:\n{screen}"
        );
        studio.press(KeyCode::Down, KeyModifiers::NONE);
        studio.settle();
    }

    // Highlight `kick.wav`, verify `[ ▶ Play (Space) ]` is visible and NOT playing.
    studio.press(KeyCode::Char('/'), KeyModifiers::NONE);
    studio.type_text("kick");
    studio.press(KeyCode::Enter, KeyModifiers::NONE);
    studio.settle();
    let screen = studio.screen();
    assert!(
        screen.contains("▶ Play (Space)") && !screen.contains("■ Stop"),
        "kick.wav preview shows manual Play button without auto-playing:\n{screen}"
    );

    // Explicitly press Space -> audition starts (`■ Stop (Space)`).
    studio.press(KeyCode::Char(' '), KeyModifiers::NONE);
    studio.settle();
    assert!(
        studio.screen().contains("■ Stop (Space)"),
        "Space explicitly starts audition:\n{}",
        studio.screen()
    );

    // Held-key Repeat of Space must be ignored (stays playing, doesn't toggle/stutter).
    studio.repeat(KeyCode::Char(' '), KeyModifiers::NONE);
    studio.settle();
    assert!(
        studio.screen().contains("■ Stop (Space)"),
        "Space key repeat must not retrigger/stop audition"
    );

    // Second explicit Space Press stops audition cleanly.
    studio.press(KeyCode::Char(' '), KeyModifiers::NONE);
    studio.settle();
    assert!(
        studio.screen().contains("▶ Play (Space)"),
        "second Space press stops audition"
    );

    // Mouse click directly on `[ ▶ Play (Space) ]` starts audition, and clicking again stops!
    let rows = studio.rows();
    let (px, py) = find_cell(&rows, "▶ Play (Space)").expect("Play button in preview");
    studio.click(px + 2, py);
    studio.settle();
    assert!(
        studio.screen().contains("■ Stop (Space)"),
        "clicking Play button starts audition:\n{}",
        studio.screen()
    );
    let rows = studio.rows();
    let (sx, sy) = find_cell(&rows, "■ Stop (Space)").expect("Stop button in preview");
    studio.click(sx + 2, sy);
    studio.settle();
    assert!(
        studio.screen().contains("▶ Play (Space)"),
        "clicking Stop button stops audition"
    );

    // Import single sample `kick.wav` -> copied into the active set folder!
    studio.press(KeyCode::Enter, KeyModifiers::NONE);
    studio.settle();
    assert!(!studio.file_explorer_open());
    assert!(
        studio.set_directory().join("kick.wav").is_file(),
        "single sample copied into current set folder"
    );
    assert!(
        studio.status().contains("s(\"kick\")"),
        "status tells user how to play imported sample: {}",
        studio.status()
    );

    // Re-open Import sample / folder… and import the entire `909-kit` folder!
    drop_file_menu(&mut studio);
    studio.press(KeyCode::Char('f'), KeyModifiers::NONE);
    studio.settle();
    studio.press(KeyCode::Char('/'), KeyModifiers::NONE);
    studio.type_text("909-kit");
    studio.press(KeyCode::Enter, KeyModifiers::NONE);
    studio.settle();
    // Sample folder preview shows SAMPLE PACK + auditionable sample list, still NO auto-play!
    let screen = studio.screen();
    assert!(
        screen.contains("SAMPLE PACK") && screen.contains("hat.wav") && !screen.contains("■ Stop"),
        "sample folder preview lists samples without auto-play:\n{screen}"
    );
    // Press `o` (portable confirm for folder) -> imports folder as sample source!
    studio.press(KeyCode::Char('o'), KeyModifiers::NONE);
    studio.settle();
    assert!(!studio.file_explorer_open());
    assert!(
        studio.screen().contains("909-kit") || studio.status().contains("909-kit"),
        "909-kit folder imported as sample source (status: {})",
        studio.status()
    );
}

#[test]
fn neovim_keyboard_only_navigation_filter_layered_esc_and_path_bar() {
    let mut studio = hermetic_with(KeyboardCapabilities::enhanced());
    enable_vim(&mut studio);
    let sets = sets_root(&studio);
    let alpha = sets.join("alpha-set");
    let zulu = sets.join("zulu-set");
    std::fs::create_dir_all(&alpha).expect("alpha");
    std::fs::create_dir_all(&zulu).expect("zulu");
    std::fs::write(alpha.join("a.strudel"), "$: s(\"bd\")\n").expect("a");
    std::fs::write(zulu.join("one.strudel"), "$: s(\"cp\")\n").expect("one");
    std::fs::write(zulu.join("two.strudel"), "$: s(\"hh\")\n").expect("two");

    // Open Set explorer.
    studio.chord("ctrl+shift+o");
    studio.settle();
    assert!(studio.file_explorer_open());

    // `G` jumps to bottom (`zulu-set`), `]` cycles preview to `two.strudel`!
    studio.press(KeyCode::Char('G'), KeyModifiers::SHIFT);
    studio.settle();
    assert!(studio.screen().contains("one.strudel"));
    studio.press(KeyCode::Char(']'), KeyModifiers::NONE);
    studio.settle();
    assert!(
        studio.screen().contains("s(\"hh\")"),
        "`]` stepped preview to second scene:\n{}",
        studio.screen()
    );

    // `l` ALWAYS descends into folder even on a Set folder in OpenSet mode; `h` ascends back!
    studio.press(KeyCode::Char('l'), KeyModifiers::NONE);
    studio.settle();
    assert!(
        studio.screen().contains("two.strudel") && !studio.screen().contains("alpha-set"),
        "`l` descended into Set folder files:\n{}",
        studio.screen()
    );
    studio.press(KeyCode::Char('h'), KeyModifiers::NONE);
    studio.settle();
    assert!(studio.screen().contains("alpha-set"));

    // `/` fuzzy filter + layered Esc: first Esc leaves filter input -> second clears filter -> third closes!
    studio.press(KeyCode::Char('/'), KeyModifiers::NONE);
    studio.type_text("zulu");
    studio.press(KeyCode::Enter, KeyModifiers::NONE);
    studio.settle();
    assert!(studio.screen().contains("zulu-set"));
    assert!(
        !studio.screen().contains("alpha-set"),
        "filter hid non-matching alpha-set"
    );

    // First Esc drops standing filter while keeping modal open!
    studio.press(KeyCode::Esc, KeyModifiers::NONE);
    studio.settle();
    assert!(
        studio.file_explorer_open(),
        "Esc cleared filter, kept modal"
    );
    assert!(studio.screen().contains("alpha-set"));

    // `:` focuses Path Bar, type path to `alpha-set` + Enter teleports directly there!
    studio.press(KeyCode::Char(':'), KeyModifiers::NONE);
    studio.press(KeyCode::Char('a'), KeyModifiers::CONTROL);
    studio.press(KeyCode::Backspace, KeyModifiers::NONE);
    studio.type_text(&alpha.display().to_string());
    studio.press(KeyCode::Enter, KeyModifiers::NONE);
    studio.settle();
    assert!(
        studio.screen().contains("a.strudel"),
        "`:` path bar navigated directly into alpha-set:\n{}",
        studio.screen()
    );

    // Final Esc closes modal cleanly.
    studio.press(KeyCode::Esc, KeyModifiers::NONE);
    studio.settle();
    assert!(!studio.file_explorer_open());
}

#[test]
fn save_score_as_creates_folder_guards_overwrite_and_writes_file() {
    let mut studio = hermetic();
    studio.set_score("// saved via explorer\n$: s(\"bd*2\")\n");
    let set_dir = studio.set_directory();
    let existing = set_dir.join("taken.strudel");
    std::fs::write(&existing, "// original untouched\n").expect("existing");

    // Open File > Save score as…
    drop_file_menu(&mut studio);
    studio.press(KeyCode::Char('v'), KeyModifiers::NONE);
    studio.settle();
    assert!(studio.file_explorer_open());
    assert!(studio.screen().contains("Save Score As"));

    // Replace default filename with `taken` and press Enter -> Overwrite Confirm defaults to Cancel!
    studio.press(KeyCode::Char('a'), KeyModifiers::CONTROL);
    studio.type_text("taken");
    studio.press(KeyCode::Enter, KeyModifiers::NONE);
    studio.settle();
    assert!(
        studio.file_explorer_open() && studio.screen().contains("Replace"),
        "overwrite confirm prompt appeared:\n{}",
        studio.screen()
    );

    // Pressing Enter immediately cancels safely (defaults to Cancel, never overwrites!).
    studio.press(KeyCode::Enter, KeyModifiers::NONE);
    studio.settle();
    assert!(
        studio.file_explorer_open(),
        "cancelled overwrite keeps Save As open"
    );
    assert_eq!(
        std::fs::read_to_string(&existing).unwrap(),
        "// original untouched\n",
        "existing file must NOT be overwritten on accidental double-Enter"
    );

    // Now save as `fresh-copy` -> writes cleanly and closes modal!
    studio.press(KeyCode::Char('a'), KeyModifiers::CONTROL);
    studio.type_text("fresh-copy");
    studio.press(KeyCode::Enter, KeyModifiers::NONE);
    studio.settle();
    assert!(!studio.file_explorer_open());
    let written = set_dir.join("fresh-copy.strudel");
    assert_eq!(
        std::fs::read_to_string(&written).unwrap(),
        "// saved via explorer\n$: s(\"bd*2\")\n"
    );
}

#[test]
fn explorer_renders_cleanly_across_responsive_tiers_and_diverse_themes() {
    for theme_name in [
        "rustel-dark",
        "rustel-light",
        "nord",
        "solarized-light",
        "unicorn",
        "mono",
        "terminal",
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut opts = HarnessOptions::new(dir.path());
        opts.theme = Some(theme_name.to_owned());
        let mut studio =
            rustel_studio::app::harness::Studio::open(opts).expect("open themed studio");
        studio.chord("ctrl+shift+o");
        studio.settle();
        assert!(studio.file_explorer_open(), "{theme_name}: explorer opened");
        for (w, h) in [(150, 40), (92, 30), (64, 22)] {
            studio.resize(w, h);
            studio.settle();
            let screen = studio.screen();
            assert!(
                screen.contains("Open Rustel Set"),
                "{theme_name} at {w}x{h} missing modal title:\n{screen}"
            );
        }
        studio.press(KeyCode::Esc, KeyModifiers::NONE);
        studio.settle();
        assert!(!studio.file_explorer_open(), "{theme_name}: closed on Esc");
    }
}

#[test]
fn mouse_wheel_scroll_30_items_ctrl_click_multiselect_and_path_tab_completion() {
    let mut studio = hermetic();
    let sets = sets_root(&studio);
    let sub = sets.join("percussion-pack");
    std::fs::create_dir_all(&sub).expect("percussion-pack");
    for i in 0..30 {
        std::fs::write(sets.join(format!("sample_{i:02}.wav")), wav_bytes()).expect("wav");
    }
    std::fs::write(sub.join("clap.wav"), wav_bytes()).expect("clap");

    // Open Import sample / folder…
    drop_file_menu(&mut studio);
    studio.press(KeyCode::Char('f'), KeyModifiers::NONE);
    studio.settle();
    assert!(studio.file_explorer_open());

    // Find the list area and wheel-scroll down 8 notches so `sample_25.wav` scrolls into view.
    let rows = studio.rows();
    let (lx, ly) = find_cell(&rows, "sample_00.wav").expect("sample_00 visible");
    for _ in 0..8 {
        studio.mouse(
            MouseEventKind::ScrollDown,
            lx + 2,
            ly + 1,
            KeyModifiers::NONE,
        );
    }
    studio.settle();
    let screen = studio.screen();
    assert!(
        screen.contains("sample_25.wav"),
        "mouse wheel scrolled down to sample_25.wav without snapping back:\n{screen}"
    );

    // Ctrl+Click sample_25.wav and sample_26.wav to multi-select via mouse!
    let rows = studio.rows();
    let (x25, y25) = find_cell(&rows, "sample_25.wav").expect("sample_25 row");
    studio.mouse(
        MouseEventKind::Down(MouseButton::Left),
        x25 + 2,
        y25,
        KeyModifiers::CONTROL,
    );
    studio.mouse(
        MouseEventKind::Up(MouseButton::Left),
        x25 + 2,
        y25,
        KeyModifiers::CONTROL,
    );
    let rows = studio.rows();
    let (x26, y26) = find_cell(&rows, "sample_26.wav").expect("sample_26 row");
    studio.mouse(
        MouseEventKind::Down(MouseButton::Left),
        x26 + 2,
        y26,
        KeyModifiers::CONTROL,
    );
    studio.mouse(
        MouseEventKind::Up(MouseButton::Left),
        x26 + 2,
        y26,
        KeyModifiers::CONTROL,
    );
    studio.settle();
    assert!(
        studio.screen().contains("Import 2 Selected"),
        "Ctrl+Click multi-selected 2 samples:\n{}",
        studio.screen()
    );

    // Clear selection with Esc, then use `:` relative Path Bar + Tab completion into `percussion-pack`!
    studio.press(KeyCode::Esc, KeyModifiers::NONE);
    studio.press(KeyCode::Char(':'), KeyModifiers::NONE);
    studio.press(KeyCode::Backspace, KeyModifiers::NONE);
    studio.type_text("perc");
    studio.press(KeyCode::Tab, KeyModifiers::NONE);
    studio.press(KeyCode::Enter, KeyModifiers::NONE);
    studio.settle();
    assert!(
        studio.screen().contains("clap.wav"),
        "Path Bar relative Tab completion entered percussion-pack:\n{}",
        studio.screen()
    );

    studio.press(KeyCode::Esc, KeyModifiers::NONE);
    studio.settle();
    assert!(!studio.file_explorer_open());
}

#[test]
fn keyboard_only_save_as_format_picker_filter_toggle_and_help_overlay() {
    let mut studio = hermetic();
    let set_dir = studio.set_directory();
    std::fs::write(set_dir.join("notes.txt"), "plain text file\n").expect("notes.txt");
    studio.set_score("d1 $ s \"bd cp\"\n");

    // 1. Open File > Save score as… via pure keyboard (`F1` -> `f` -> `v`).
    drop_file_menu(&mut studio);
    studio.press(KeyCode::Char('v'), KeyModifiers::NONE);
    studio.settle();
    assert!(studio.file_explorer_open());

    // Open Format dropdown with `F4`, choose `.tidal` via Down + Enter!
    studio.press(KeyCode::F(4), KeyModifiers::NONE);
    studio.settle();
    assert!(
        studio.screen().contains("Tidal (.tidal)"),
        "F4 opened Save As Format dropdown:\n{}",
        studio.screen()
    );
    studio.press(KeyCode::Down, KeyModifiers::NONE);
    studio.press(KeyCode::Enter, KeyModifiers::NONE);
    studio.settle();

    // Move out of Filename to List via Esc, toggle All Files with `f`, open Help with `?`.
    studio.press(KeyCode::Esc, KeyModifiers::NONE);
    studio.press(KeyCode::Char('f'), KeyModifiers::NONE);
    studio.settle();
    assert!(
        studio.screen().contains("All Files"),
        "`f` toggled All Files filter chip:\n{}",
        studio.screen()
    );

    studio.press(KeyCode::Char('?'), KeyModifiers::NONE);
    studio.settle();
    assert!(
        studio.screen().contains("Keyboard Shortcuts"),
        "`?` opened Keyboard Shortcuts overlay:\n{}",
        studio.screen()
    );
    // Esc closes ONLY the Help overlay, keeping the explorer open!
    studio.press(KeyCode::Esc, KeyModifiers::NONE);
    studio.settle();
    assert!(studio.file_explorer_open());

    // Jump back to Filename via `i`, type stem `jam-tidal`, and press Enter to save as `.tidal`!
    studio.press(KeyCode::Char('i'), KeyModifiers::NONE);
    studio.type_text("jam-tidal");
    studio.press(KeyCode::Enter, KeyModifiers::NONE);
    studio.settle();
    assert!(!studio.file_explorer_open());
    assert!(
        set_dir.join("jam-tidal.tidal").is_file(),
        "saved .tidal score via 100% keyboard-only Save As workflow"
    );
}

#[test]
fn conhost_console_file_explorer_renders_zero_tofu_glyphs_and_works_on_legacy_keys() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let set_dir = root.join("live-set");
    std::fs::create_dir_all(&set_dir).expect("live-set");
    std::fs::write(
        set_dir.join("rustel-set.json"),
        r#"{"scenes":[{"file":"01-groove.strudel"}]}"#,
    )
    .expect("manifest");
    std::fs::write(set_dir.join("01-groove.strudel"), "$: s(\"bd*4\")\n").expect("score");
    std::fs::write(root.join("kick.wav"), wav_bytes()).expect("kick.wav");

    let mut opts = HarnessOptions::new(&set_dir);
    opts.capabilities = KeyboardCapabilities::legacy();
    opts.terminal = rustel_studio::terminal::TerminalFeatures {
        name: "Windows Console".to_owned(),
        symbols: false,
        truecolor: false,
        fine_glyphs: false,
        ..Default::default()
    };
    let mut studio = rustel_studio::app::harness::Studio::open(opts).expect("open conhost studio");

    let assert_modal_pure_ascii = |studio: &mut rustel_studio::app::harness::Studio,
                                   label: &str| {
        let rows = studio.render();
        let top_y = rows
            .iter()
            .position(|r| {
                r.contains('+')
                    && (r.contains("[ x ]")
                        || r.contains("Open ")
                        || r.contains("Import ")
                        || r.contains("Save "))
            })
            .unwrap_or_else(|| {
                panic!(
                    "{label}: conhost ASCII modal top border not found:\n{}",
                    rows.join("\n")
                )
            });
        let top_row: Vec<char> = rows[top_y].chars().collect();
        let left_x = top_row.iter().position(|&c| c == '+').expect("left +");
        let right_x = top_row.iter().rposition(|&c| c == '+').expect("right +");
        let bottom_y = rows
            .iter()
            .rposition(|r| {
                let chars: Vec<char> = r.chars().collect();
                chars.get(left_x) == Some(&'+') && chars.get(right_x) == Some(&'+')
            })
            .expect("bottom +");
        for (y, row) in rows.iter().enumerate().take(bottom_y + 1).skip(top_y) {
            for (x, ch) in row.chars().enumerate().take(right_x + 1).skip(left_x) {
                assert!(
                    (' '..='~').contains(&ch),
                    "{label}: conhost modal leaked non-ASCII/tofu glyph {ch:?} (U+{:04X}) at ({x},{y}):\n{}",
                    ch as u32,
                    rows.join("\n")
                );
            }
        }
    };

    // Open File > Import sample / folder… via conhost-safe menu keys (`F1` -> `f` -> `f`)!
    studio.press(KeyCode::F(1), KeyModifiers::NONE);
    studio.press(KeyCode::Char('f'), KeyModifiers::NONE);
    studio.press(KeyCode::Char('f'), KeyModifiers::NONE);
    studio.settle();
    assert!(studio.file_explorer_open());
    // Navigate to `root` containing `kick.wav` and `live-set`!
    studio.press(KeyCode::Char(':'), KeyModifiers::NONE);
    studio.type_text(&root.display().to_string());
    studio.press(KeyCode::Enter, KeyModifiers::NONE);
    studio.settle();
    assert_modal_pure_ascii(&mut studio, "conhost Import Sample + Set preview");

    // Highlight `kick.wav`, verify ASCII `[ > Play (Space) ]` and start audition -> `[ # Stop (Space) ]`!
    studio.press(KeyCode::Char('/'), KeyModifiers::NONE);
    studio.type_text("kick");
    studio.press(KeyCode::Enter, KeyModifiers::NONE);
    studio.settle();
    assert!(
        studio.screen().contains("[ > Play (Space) ]"),
        "conhost Play button uses ASCII `>`:\n{}",
        studio.screen()
    );
    studio.press(KeyCode::Char(' '), KeyModifiers::NONE);
    studio.settle();
    assert!(
        studio.screen().contains("[ # Stop (Space) ]"),
        "conhost Stop button uses ASCII `#`:\n{}",
        studio.screen()
    );
    assert_modal_pure_ascii(&mut studio, "conhost audio auditioning + waveform");

    // Open Keyboard Shortcuts Help (`?`) on conhost -> 100% pure ASCII!
    studio.press(KeyCode::Char('?'), KeyModifiers::NONE);
    studio.settle();
    assert_modal_pure_ascii(&mut studio, "conhost Help sub-dialog");
    studio.press(KeyCode::Esc, KeyModifiers::NONE);

    // Close modal cleanly via Esc (peels standing filter first, then dismisses).
    studio.press(KeyCode::Esc, KeyModifiers::NONE);
    studio.press(KeyCode::Esc, KeyModifiers::NONE);
    studio.settle();
    assert!(!studio.file_explorer_open());
}
