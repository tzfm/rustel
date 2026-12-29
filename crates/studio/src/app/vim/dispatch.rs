//! Vim key dispatch outside the editor.
//!
//! The editor owns the text. This module owns every decision the studio
//! makes before the editor sees a Vim key: who else has the keyboard, the
//! mapping queue, and the built-in key. The generic editor glue only asks
//! this module and never reads a Vim mode itself.

use super::super::*;

/// A reason a key must not reach the Vim engine. Add a rule to the stage
/// where it belongs instead of adding an if to [`dispatch`].
type Bypass = fn(&App, &KeyEvent) -> bool;

/// Keys another surface owns before mappings are considered.
const BEFORE_MAPPINGS: &[Bypass] = &[remote_control_key, remote_sheet_key];

/// Keys that fall through after mappings had their chance.
const AFTER_MAPPINGS: &[Bypass] = &[learned_layer_shortcut, direct_pane_key, panel_escape];

/// Route one key through the Vim engine. `false` sends it to the ordinary
/// studio routing.
pub(crate) fn dispatch(app: &mut App, key: KeyEvent) -> Result<bool, RuntimeError> {
    if BEFORE_MAPPINGS.iter().any(|rule| rule(app, &key)) {
        return Ok(false);
    }
    let moment = app.moment();
    if app
        .scenes
        .current_mut()
        .editor
        .vim_queue_mapped_key(key, moment)
    {
        drain_mappings(app, false)?;
        app.dirty_frame = true;
        return Ok(true);
    }
    if AFTER_MAPPINGS.iter().any(|rule| rule(app, &key)) {
        return Ok(false);
    }
    dispatch_builtin(app, key)
}

/// A machine sends normal keys, not Vim modes.
fn remote_control_key(app: &App, _key: &KeyEvent) -> bool {
    app.remote_key_event
}

/// The remote sheet has the keyboard while it is open: its address and
/// token are typed into, and its rows answer to j/k. Vim waits.
fn remote_sheet_key(app: &App, _key: &KeyEvent) -> bool {
    #[cfg(feature = "remote-control")]
    {
        app.remote_panel_open
    }
    #[cfg(not(feature = "remote-control"))]
    {
        let _ = app;
        false
    }
}

/// A learnt studio chord on a key the Vim layer would take wins, as the
/// player asked. A pending Vim command keeps its key.
pub(crate) fn learned_layer_shortcut(app: &App, key: &KeyEvent) -> bool {
    !app.editor().vim_has_pending_command()
        && app.keybinds.takes_vim_layer_key(key)
        && match key.kind {
            KeyEventKind::Press => app.keybinds.override_action_for(key).is_some(),
            KeyEventKind::Repeat => app.pane_movement_binding(key).is_some(),
            KeyEventKind::Release => false,
        }
}

/// An unmapped direct pane chord goes to Studio after Vim mappings have
/// had their turn. The editor must not turn it into a caret motion.
fn direct_pane_key(app: &App, key: &KeyEvent) -> bool {
    app.focus == Focus::Editor
        && (super::super::keyboard::pane_direction_chord(key).is_some()
            || super::super::keyboard::pane_dock_chord(key))
}

/// Vim Normal does not eat the Esc that puts an open panel away. A sheet
/// left behind the editor is otherwise impossible to close.
fn panel_escape(app: &App, key: &KeyEvent) -> bool {
    key.code == KeyCode::Esc
        && key.modifiers.is_empty()
        && app.focus == Focus::Editor
        && app.front_panel().is_some()
        && app.editor().vim_is_normal()
        && !app.editor().vim_has_pending_command()
}

pub(crate) fn flush_timeout(app: &mut App) -> Result<(), RuntimeError> {
    if app.editor().vim_mapping_timed_out(app.moment()) {
        flush_pending(app)?;
    }
    Ok(())
}

pub(crate) fn flush_pending(app: &mut App) -> Result<(), RuntimeError> {
    drain_mappings(app, true)
}

/// Leave Vim before an action that did not come from the keyboard. A held
/// mapping prefix or Insert must not change what a pad or knob does.
pub(crate) fn interrupt(app: &mut App) -> Result<(), RuntimeError> {
    flush_pending(app)?;
    leave_key_modes(app);
    Ok(())
}

/// Leave Visual and drop a pending command in every score, as a studio
/// chord does before its action.
fn leave_key_modes(app: &mut App) {
    for scene in app.scenes.scenes_mut() {
        scene.editor.interrupt_key_mode();
    }
}

fn drain_mappings(app: &mut App, force: bool) -> Result<(), RuntimeError> {
    while let Some((mapped, remaining)) =
        app.scenes.current_mut().editor.vim_take_mapped_keys(force)
    {
        for step in mapped {
            match step {
                crate::vim_config::VimMappedKey::Key(key) => {
                    if app.editor_accepts_raw_paste() && dispatch_builtin(app, key)? {
                        if app.editor().vim_motion_blocked() {
                            break;
                        }
                    } else {
                        app.route_terminal_event(Event::Key(key), false)?;
                    }
                }
                crate::vim_config::VimMappedKey::Action(action) => {
                    // A Studio action is not a Vim motion. It leaves Vim
                    // as its chord does, so a pending operator does not
                    // wait for the next key and Visual does not outlive
                    // an edit.
                    leave_key_modes(app);
                    app.dispatch_bind_action(action, false)?;
                }
            }
        }
        for key in remaining {
            app.handle_terminal_event(Event::Key(key))?;
        }
    }
    app.refresh_editor_shortcut_hints();
    Ok(())
}

fn dispatch_builtin(app: &mut App, key: KeyEvent) -> Result<bool, RuntimeError> {
    // A key that comes up, and Shift or Ctrl on its own, are Vim's and
    // command nothing. An armed slider and an error both stay.
    if app.editor().uses_modal_keys()
        && (key.kind == KeyEventKind::Release || matches!(key.code, KeyCode::Modifier(_)))
    {
        return Ok(true);
    }
    let kind = key.kind;
    let mut key = crate::vim_config::canonical_key(key);
    key.kind = kind;
    let pending = app.editor().vim_has_pending_command();
    // A put reads the register every scene shares. Vim's own put then keeps
    // its linewise and Visual rules for it.
    if app.editor().vim_key_puts(&key) {
        super::register::load_for_put(app);
    }
    let register_writes = app.editor().vim_register_writes();
    let before = app.editor().revision();
    let previous_caret = app.editor().primary_selection().head.0;
    let moment = app.moment();
    let atomic_delete_range = if !app.editor().vim_is_insert()
        && matches!(key.code, KeyCode::Char('x') | KeyCode::Delete)
    {
        app.slider_delete_range(&Command::DeleteForward)
    } else {
        None
    };
    let outcome = app
        .scenes
        .current_mut()
        .editor
        .vim_key(key, moment, atomic_delete_range);
    let mut handled = match outcome {
        Ok(handled) => {
            if handled {
                app.clear_error(ErrorOwner::Editor);
            }
            handled
        }
        Err(error) => {
            app.set_error(ErrorOwner::Editor, error.to_string());
            true
        }
    };
    if !handled && pending {
        app.scenes.current_mut().editor.vim_cancel_pending();
        handled = true;
    }
    if !handled && let Some(command) = app.editor().vim_insert_command(key) {
        // Typing lets a clicked slider go, as it does outside Vim.
        if edits_document(&command) {
            app.disarm_slider();
        }
        app.dispatch_editor(command)?;
        return Ok(true);
    }
    if handled {
        // A yank or delete fills the register. It is the newest copy, even
        // when the same text was yanked before.
        if app.editor().vim_register_writes() != register_writes {
            super::register::keep_yank(app);
        }
        if app.editor().revision() != before || app.editor().vim_needs_escape() {
            app.focus = Focus::Editor;
        }
        if app.editor().revision() != before {
            #[cfg(feature = "hydra")]
            app.sync_settings_webcam_preview();
            app.disarm_slider();
            app.drop_pane_selection();
        } else if app.editor().primary_selection().head.0 != previous_caret
            || !app.editor().vim_key_in_progress()
        {
            // The key was Vim's, so the arrows are the caret's again, also
            // where the caret had nowhere to go.
            app.disarm_slider();
        }
        app.after_document_change(before, true);
        app.warp_caret_over_sliders(previous_caret);
        app.dirty_frame = true;
    }
    // `:w` and `:wq` are the studio's to do: the editor only reads them.
    // They run last, because `:wq` takes the editor away.
    match app.scenes.current_mut().editor.take_vim_request() {
        Some(crate::editor::VimRequest::Write) => app.save_scene(),
        Some(crate::editor::VimRequest::WriteClose) => {
            app.save_scene();
            app.close_scene();
        }
        None => {}
    }
    Ok(handled)
}

/// The parsed mappings every editor follows. The settings fan-out stays
/// generic; the Vim package owns only the mapping source.
pub(crate) fn mappings(app: &App) -> std::sync::Arc<crate::vim_config::VimMappings> {
    app.vim_config.mappings()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::support::*;
    use crate::editor::{Editor, Selection};
    use crate::vim_config::VimMappings;

    /// A score in Vim Normal with the caret at its start, beneath the
    /// shipped mappings and `vimrc`.
    fn vim_app(directory: &std::path::Path, source: &str, vimrc: &str) -> App {
        let mut app = app_over(directory);
        app.scenes.current_mut().editor = Editor::new(source).expect("editor");
        app.ui_settings.editor_keybindings = crate::editor::EditorKeybindings::Vim;
        app.vim_config
            .set_mappings_for_test(VimMappings::parse_with_defaults(vimrc).expect("mappings"));
        app.sync_editor_keybindings();
        app.editor_mut()
            .set_selection(Selection::caret(ByteOffset(0)))
            .expect("caret");
        app.focus = Focus::Editor;
        app
    }

    /// Only an update makes a slider a control. A delete is no undo.
    #[test]
    fn a_normal_mode_edit_makes_no_control_of_an_unevaluated_slider() {
        let directory = tempfile::tempdir().expect("temp dir");
        let mut app = vim_app(directory.path(), "xs(\"bd\").gain(slider(0.5, 0, 1))\n", "");
        let scene = app.scenes.current().id;
        app.live_sliders.insert(
            scene,
            LiveSliderSet {
                revision: app.editor().revision(),
                sliders: Vec::new(),
            },
        );
        typed(&mut app, "x");
        assert!(app.editor().source().starts_with("s("));
        assert!(app.live_chips(scene).is_empty());
    }

    fn typed(app: &mut App, keys: &str) {
        for character in keys.chars() {
            let modifiers = if character.is_ascii_uppercase() {
                KeyModifiers::SHIFT
            } else {
                KeyModifiers::NONE
            };
            press(app, KeyCode::Char(character), modifiers);
        }
    }

    #[test]
    fn colon_w_saves_under_the_title_and_plays_nothing() {
        let directory = tempfile::tempdir().expect("temp dir");
        let source = "// @title night drive\n$: s(\"bd\")\n";
        let mut app = vim_app(directory.path(), source, "");
        app.scenes.current_mut().refresh_dirty();
        assert!(app.scenes.current().dirty);
        let installs = app.next_request_id;

        typed(&mut app, ":w");
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        app.wait_for_saves();

        let scene = app.scenes.current();
        assert_eq!(scene.name(), "night drive");
        assert_eq!(std::fs::read_to_string(&scene.path).unwrap(), source);
        assert!(!scene.dirty);
        assert_eq!(app.next_request_id, installs, "nothing was sent to play");
    }

    #[test]
    fn colon_w_says_it_saved() {
        let directory = tempfile::tempdir().expect("temp dir");
        let mut app = vim_app(directory.path(), "$: s(\"cp\")\n", "");
        app.scenes.current_mut().refresh_dirty();
        let name = app.scenes.current().name();
        typed(&mut app, ":w");
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(app.status, format!("saved {name:?}"));
    }

    #[test]
    fn colon_wq_saves_and_closes_the_tab() {
        let directory = tempfile::tempdir().expect("temp dir");
        let mut app = vim_app(directory.path(), "$: s(\"bd\")\n", "");
        app.new_scene(false);
        let source = "$: s(\"hh*8\")\n";
        app.scenes.current_mut().editor = Editor::new(source).expect("editor");
        app.sync_editor_keybindings();
        app.scenes.current_mut().refresh_dirty();
        let path = app.scenes.current().path.clone();
        let scores = app.scenes.score_count();

        typed(&mut app, ":wq");
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);

        assert_eq!(app.scenes.score_count(), scores - 1);
        assert_eq!(std::fs::read_to_string(path).unwrap(), source);
    }

    /// A mapped panel action runs as its chord does where the keyboard
    /// is, learnt chord or not, and says so when it has no use here.
    #[test]
    fn a_mapped_panel_action_runs_as_its_chord_does() {
        let directory = tempfile::tempdir().expect("temp dir");
        let mut app = vim_app(
            directory.path(),
            "$: s(\"sine\")\n",
            "nnoremap <Space>T <Action:focus-timeline>\n",
        );
        let tape = write_tape(
            directory.path(),
            "2026-09-08T12-00-00",
            &[(0.0, "$: s(\"sine\")"), (2.0, "$: s(\"sine\") // two")],
        );
        app.open_replay_tab(&tape);
        app.sync_editor_keybindings();
        app.frame = Rect::new(0, 0, 120, 30);
        let mut regions = view::regions(app.frame, false, 1, false, false, None, None);
        app.split_replay_timelines(&mut regions);
        app.regions = regions;
        assert!(app.timeline_visible(), "the tape shows its timeline");

        app.focus = Focus::Editor;
        typed(&mut app, " T");
        assert_eq!(app.focus, Focus::Timeline, "Space T focuses the timeline");

        let chord = crate::keybinds::KeyCombo::parse("ctrl+shift+f8").expect("chord");
        app.learn_keybind(BindAction::FocusTimeline, Some(chord));
        app.focus = Focus::Editor;
        typed(&mut app, " T");
        assert_eq!(
            app.focus,
            Focus::Timeline,
            "the mapping follows the learnt chord"
        );

        app.focus = Focus::Editor;
        app.regions.panes[0].timeline = Rect::default();
        typed(&mut app, " T");
        assert_eq!(app.focus, Focus::Editor);
        assert!(
            app.status.contains(BindAction::FocusTimeline.label()),
            "{}",
            app.status
        );
    }

    /// A mapped action leaves Visual as its chord does. `Vjgc` and
    /// `Vj` with Ctrl+/ end in the same text, mode and caret, and so do
    /// the keys after them.
    #[test]
    fn a_mapped_comment_leaves_visual_as_its_chord_does() {
        let directory = tempfile::tempdir().expect("temp dir");
        let run = |source: &str, mapped: bool, after: &[(KeyCode, KeyModifiers)]| {
            let mut app = vim_app(directory.path(), source, "");
            typed(&mut app, "Vj");
            if mapped {
                typed(&mut app, "gc");
            } else {
                press(&mut app, KeyCode::Char('/'), KeyModifiers::CONTROL);
            }
            let mut seen = vec![(
                app.editor().source(),
                app.editor().vim_label(),
                app.editor().primary_selection(),
            )];
            for (code, modifiers) in after {
                press(&mut app, *code, *modifiers);
                seen.push((
                    app.editor().source(),
                    app.editor().vim_label(),
                    app.editor().primary_selection(),
                ));
            }
            assert!(
                app.errors.get(ErrorOwner::Editor).is_none(),
                "{:?}",
                app.errors.get(ErrorOwner::Editor)
            );
            seen
        };
        let keys = [
            (KeyCode::Char('j'), KeyModifiers::NONE),
            (KeyCode::Esc, KeyModifiers::NONE),
            (KeyCode::Char('x'), KeyModifiers::NONE),
        ];
        let chord = run("a\nb\nc\n", false, &keys);
        assert_eq!(
            chord[0].0, "// a\n// b\nc\n",
            "the chord comments two lines"
        );
        assert_eq!(run("a\nb\nc\n", true, &keys), chord);

        let keys = [
            (KeyCode::Char('d'), KeyModifiers::CONTROL),
            (KeyCode::Char('x'), KeyModifiers::NONE),
        ];
        let chord = run("// a\n// b\n", false, &keys);
        assert_eq!(chord[0].0, "a\nb\n", "the chord uncomments two lines");
        assert_eq!(run("// a\n// b\n", true, &keys), chord);
    }

    /// The shipped `gcl` map shares its first keys with the `gc` operator,
    /// so the keys go through the maps here.
    #[test]
    fn gc_comments_the_lines_of_a_motion_or_text_object() {
        let directory = tempfile::tempdir().expect("temp dir");
        let source = "a\nb\n\nc\nd\n";
        for (keys, expected) in [
            ("gcc", "// a\nb\n\nc\nd\n"),
            ("2gcc", "// a\n// b\n\nc\nd\n"),
            ("gcj", "// a\n// b\n\nc\nd\n"),
            ("gc3j", "// a\n// b\n\n// c\nd\n"),
            ("gcip", "// a\n// b\n\nc\nd\n"),
            ("gcG", "// a\n// b\n\n// c\n// d\n"),
            ("Ggcgg", "// a\n// b\n\n// c\n// d\n"),
            ("gccgcc", source),
            ("gcc3j.", "// a\nb\n\n// c\nd\n"),
            ("gcipu", source),
            // Another operator ends the command, and the text stays.
            ("gcd", source),
            ("dgc", source),
        ] {
            let mut app = vim_app(directory.path(), source, "");
            typed(&mut app, keys);
            assert_eq!(app.editor().source(), expected, "{keys}");
            assert_eq!(
                app.editor().vim_label().as_deref(),
                Some("NORMAL"),
                "{keys}"
            );
        }
    }

    /// A yank stays out of the system clipboard, and it puts in another
    /// scene by its own rules: `y2$` is characterwise though it ends in a
    /// line break.
    #[test]
    fn a_yank_keeps_the_clipboard_and_puts_in_any_scene() {
        let directory = tempfile::tempdir().expect("temp dir");
        let mut app = vim_app(directory.path(), "abc\n\nxyz\n", "");
        app.clipboard
            .set_text("from another app".into())
            .expect("a copy elsewhere");
        typed(&mut app, "y2$");
        assert_eq!(
            app.clipboard.get_text().expect("clipboard"),
            "from another app"
        );
        app.new_scene(true);
        app.focus = Focus::Editor;
        typed(&mut app, "2p");
        assert_eq!(app.editor().source(), "aabc\nabc\nbc\n\nxyz\n");
    }

    /// With the system clipboard shared, a yank is the newest copy even
    /// when the register already holds the same text: a copy made elsewhere
    /// in between must not win the put.
    #[test]
    fn the_same_yank_again_is_the_newest_copy() {
        let directory = tempfile::tempdir().expect("temp dir");
        let mut app = vim_app(
            directory.path(),
            "x
y
",
            "",
        );
        app.ui_settings.vim_clipboard = true;
        typed(&mut app, "yy");
        assert_eq!(app.clipboard.get_text().expect("yank"), "x\n");
        app.clipboard
            .set_text("foo".into())
            .expect("a copy elsewhere");
        typed(&mut app, "yy");
        assert_eq!(
            app.clipboard.get_text().expect("yank again"),
            "x\n",
            "the second yank did not reach the clipboard"
        );
        typed(&mut app, "p");
        assert_eq!(app.editor().source(), "x\nx\ny\n");

        // Turned off, the register keeps the newest yank.
        app.ui_settings.vim_clipboard = false;
        typed(&mut app, "p");
        assert_eq!(app.editor().source(), "x\nx\nx\ny\n");
    }

    /// An empty change and `:wq` keep the last yank for the next put, in
    /// the register and in the shared clipboard.
    #[test]
    fn a_yank_outlives_an_empty_change_and_colon_wq() {
        let directory = tempfile::tempdir().expect("temp dir");
        let mut app = vim_app(directory.path(), "y\n", "");
        app.ui_settings.vim_clipboard = true;
        app.new_scene(false);
        app.scenes.current_mut().editor = Editor::new("x\n\n").expect("editor");
        app.sync_editor_keybindings();

        typed(&mut app, "yyjC");
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        typed(&mut app, ":wq");
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(app.editor().source(), "y\n", "the first scene is back");
        assert_eq!(app.clipboard.get_text().expect("clipboard"), "x\n");

        typed(&mut app, "p");
        assert_eq!(app.editor().source(), "y\nx\n");
    }

    #[test]
    fn copy_with_prebakes_runs_from_a_vim_action_mapping() {
        let directory = tempfile::tempdir().expect("temp dir");
        let mut app = vim_app(
            directory.path(),
            "$: n('0 1').sw()\n",
            "nnoremap <Space>b <Action:copy-with-prebakes>\n",
        );
        app.persist_prebake(
            PrebakeScope::Local,
            "register('sw', (pat) => pat.gain(0.5))\n",
        );
        app.focus = Focus::Editor;
        typed(&mut app, " b");

        let copied = app.clipboard.get_text().expect("clipboard text");
        assert!(copied.contains("register('sw', (pat) => pat.gain(0.5))"));
        assert!(copied.ends_with("$: n('0 1').sw()\n"));
        assert_eq!(app.status, "copied score with 1 prebake definition");
    }

    #[test]
    fn format_and_visual_stack_lanes_work_in_vim_mode() {
        let directory = tempfile::tempdir().expect("temp dir");
        let mut app = vim_app(
            directory.path(),
            "$: s(\"bd\").gain( .8 )\n$: s(\"hh\").gain( .4 )\n$: s(\"cp\").gain( .2 )\n",
            "nnoremap <Space>f <Action:format>\nvnoremap <Space>f <Action:format>\n",
        );
        app.focus = Focus::Editor;

        // Mapped `<Action:format>` from Visual formats ONLY the selected lane root.
        typed(&mut app, "V f");
        assert_eq!(
            app.editor().source(),
            "$: s(\"bd\").gain(.8)\n$: s(\"hh\").gain( .4 )\n$: s(\"cp\").gain( .2 )\n"
        );
        assert_eq!(app.status, "formatted");
        assert!(app.editor().vim_is_normal(), "returned to Normal mode");
        assert_eq!(
            app.editor().primary_selection().head.0,
            0,
            "the caret stays on its line, not on the one after the band"
        );

        // Vim linewise Visual over lanes 1 and 2 (`Vj`), then Ctrl+J -> Enter stacks them.
        typed(&mut app, "Vj");
        press(&mut app, KeyCode::Char('j'), KeyModifiers::CONTROL);
        let (_, rows) = app
            .smart_action_view()
            .expect("quick action opens from Visual");
        assert!(rows[0].contains("stack"), "{rows:?}");
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(
            app.editor().source(),
            "$: stack(\n  s(\"bd\").gain(.8),\n  s(\"hh\").gain( .4 ),\n)\n$: s(\"cp\").gain( .2 )\n"
        );
        assert!(app.editor().vim_is_normal(), "returned to Normal mode");

        // Visual selection across the stack and lane 3 (`VG`) formats both roots.
        typed(&mut app, "VG f");
        assert_eq!(
            app.editor().source(),
            "$: stack(\n  s(\"bd\").gain(.8),\n  s(\"hh\").gain(.4),\n)\n\n$: s(\"cp\").gain(.2)\n"
        );
        assert_eq!(app.status, "formatted");
        assert!(
            app.editor().vim_is_normal(),
            "returned to Normal after Visual format"
        );

        // In Normal it formats the whole score, and the caret stays on its code.
        let moment = app.moment();
        let end = app.editor().source().len();
        let untidy = "$: s( \"bd\" )\n$: s( \"hh\" )\n";
        app.scenes
            .current_mut()
            .editor
            .apply_transaction(
                Transaction::new(EditOrigin::Programmatic)
                    .replace(Edit::new(ByteOffset(0)..ByteOffset(end), untidy)),
                moment,
            )
            .expect("untidy score");
        let caret = untidy.find("hh").unwrap();
        app.editor_mut()
            .set_selection(crate::editor::Selection::caret(ByteOffset(caret)))
            .expect("caret on hh");
        typed(&mut app, " f");
        let source = app.editor().source();
        assert_eq!(source, "$: s(\"bd\")\n\n$: s(\"hh\")\n");
        assert!(source[app.editor().primary_selection().head.0..].starts_with("hh"));
        assert!(app.editor().vim_is_normal(), "stayed in Normal mode");
    }
}
