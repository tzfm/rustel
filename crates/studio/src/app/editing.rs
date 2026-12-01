//! Glue between the studio and the text editor. Keys and mouse events are
//! passed to the focused score's editor here, and so is the bookkeeping after
//! an edit: marking the scene dirty, scheduling lint, refreshing virtual rows
//! and moving the caret past rendered sliders. The editor's Update and Stop
//! effects are also turned into saves, evaluations and transport stops here.

use super::*;

impl App {
    pub(super) fn sync_editor_keybindings(&mut self) {
        self.keybinds
            .set_editor_keybindings(self.ui_settings.editor_keybindings);
        let mappings = super::vim::mappings(self);
        for scene in self.scenes.scenes_mut() {
            scene
                .editor
                .set_keybindings(self.ui_settings.editor_keybindings);
            scene
                .editor
                .set_vim_mappings(std::sync::Arc::clone(&mappings));
        }
        self.refresh_editor_shortcut_hints();
    }

    pub(super) fn editor_cursor_shape(&self) -> super::super::terminal::CaretShape {
        use super::super::terminal::CaretShape;
        // Vim shapes follow the mode: a block in Normal and Visual, a bar
        // in Insert. The setting and its blink do not apply, so typing
        // cannot restart a blink phase on every key. A focused panel holds
        // the one caret, so its field's mode decides there, not the score's.
        if self.editor().uses_modal_keys() {
            let typing = match self.focus {
                Focus::Panel(kind) => self.panel_is_typing(kind),
                Focus::Editor | Focus::Timeline => self.editor().accepts_typed_text(),
            };
            return if typing {
                CaretShape::SteadyBar
            } else {
                CaretShape::SteadyBlock
            };
        }
        if self.editor_accepts_raw_paste() && !self.editor().accepts_typed_text() {
            CaretShape::SteadyBlock
        } else {
            self.theme.caret_shape(self.ui_settings.caret_shape)
        }
    }

    /// Typed text has a place in the editor when the editor accepts it, or
    /// when a machine sent it. A remote key is literal text in every mode.
    pub(super) fn editor_takes_typed_text(&self) -> bool {
        self.remote_key_event || self.editor().accepts_typed_text()
    }

    /// Leave any pending key mode before an action from outside the
    /// keyboard. The Vim package owns how a mode is left.
    pub(super) fn interrupt_key_input(&mut self) -> Result<(), RuntimeError> {
        super::vim::interrupt(self)
    }

    pub(super) fn forward_mouse_to_editor(
        &mut self,
        mouse: MouseEvent,
    ) -> Result<(), RuntimeError> {
        let Some(map_area) = self.focused_map().map(|map| map.area()) else {
            return Ok(());
        };
        let before = self.editor().revision();
        let viewport_before = self.editor().viewport();
        let previous_caret = self.editor().primary_selection().head.0;
        let moment = self.moment();
        let outcome = {
            let map = self.panes[self.focused]
                .last_map
                .as_ref()
                .expect("checked above");
            self.scenes
                .current_mut()
                .editor
                .mouse_event(mouse, map, moment)
        };
        let outcome = outcome.and_then(|changed| {
            self.scenes.current_mut().editor.normalize_after_input()?;
            Ok(changed)
        });
        match outcome {
            Ok(changed) => {
                self.clear_error(ErrorOwner::Editor);
                self.dirty_frame |= changed;
            }
            Err(error) => self.set_error(ErrorOwner::Editor, error.to_string()),
        }
        self.after_document_change(before, false);
        self.warp_caret_over_sliders(previous_caret);
        if self.editor().viewport() != viewport_before {
            match self.editor().screen_map(map_area) {
                Ok(map) => self.panes[self.focused].last_map = Some(map),
                Err(error) => {
                    self.invalidate_maps();
                    self.set_error(ErrorOwner::Interface, error.to_string());
                }
            }
        }
        Ok(())
    }

    pub(super) fn dispatch_editor(&mut self, command: Command) -> Result<(), RuntimeError> {
        let may_restore_savepoint = matches!(command, Command::Undo | Command::Redo);
        let before = self.editor().revision();
        let previous_caret = self.editor().primary_selection().head.0;
        let moment = self.moment();
        let outcome =
            self.scenes
                .current_mut()
                .editor
                .dispatch(command, moment, &mut *self.clipboard);
        // A client's keys use normal editing even with Vim on: Normal mode's
        // caret rule would step back onto each character a client types at
        // the end of a line, and the next would go in before it.
        let remote = self.remote_key_event;
        let outcome = outcome.and_then(|effects| {
            if !remote {
                self.scenes.current_mut().editor.normalize_after_input()?;
            }
            Ok(effects)
        });
        match outcome {
            Ok(effects) => {
                self.clear_error(ErrorOwner::Editor);
                for effect in effects {
                    self.handle_editor_effect(effect)?;
                }
            }
            Err(error) => self.set_error(ErrorOwner::Editor, error.to_string()),
        }
        self.after_document_change(before, may_restore_savepoint);
        self.warp_caret_over_sliders(previous_caret);
        self.dirty_frame = true;
        Ok(())
    }

    pub(super) fn after_document_change(&mut self, before: Revision, may_restore_savepoint: bool) {
        let scene = self.scenes.current().id;
        self.after_edit(scene, before, may_restore_savepoint);
    }

    /// A rendered control is one block: a caret that lands strictly inside
    /// its call is warped across it, in the direction it was travelling -
    /// Right from before the widget lands after it, Left the reverse, and a
    /// click takes the nearer edge. What cannot rest inside cannot silently
    /// un-render or edit the call's hidden text.
    pub(super) fn warp_caret_over_sliders(&mut self, previous: usize) {
        let scene_id = self.scenes.current().id;
        let selection = self.editor().primary_selection();
        if !selection.is_empty() {
            return;
        }
        let caret = selection.head.0;
        let Some(chip) = self
            .live_chips(scene_id)
            .into_iter()
            .find(|chip| caret > chip.call.start && caret < chip.span.from)
        else {
            return;
        };
        let target = if previous <= chip.call.start {
            chip.span.from
        } else if previous >= chip.span.from || caret - chip.call.start <= chip.span.from - caret {
            chip.call.start
        } else {
            chip.span.from
        };
        let _ = self
            .scenes
            .current_mut()
            .editor
            .set_selection(super::super::editor::Selection::caret(ByteOffset(target)));
        self.dirty_frame = true;
    }

    /// Bookkeeping after `scene`'s text may have changed.
    pub(super) fn after_edit(
        &mut self,
        scene_id: SceneId,
        before: Revision,
        may_restore_savepoint: bool,
    ) {
        let Some(scene) = self.scenes.get_mut(scene_id) else {
            return;
        };
        if scene.editor.revision() == before {
            return;
        }
        // `visual_revision` deliberately survives: it names the revision
        // the installed layout was evaluated at, and every decoration is
        // followed forward from there rather than discarded.
        if may_restore_savepoint {
            scene.refresh_dirty();
        } else {
            scene.dirty = true;
        }
        self.last_edit_at = Instant::now();
        self.lint_pending = true;
        self.auto_evaluate_due = true;
        self.readiness_due = Some((scene_id, self.last_edit_at + READINESS_SETTLE));
        self.marks_muted = Some(scene_id);
        self.invalidate_maps();
        // A widget whose call was just deleted or commented out gives
        // its rows back at once, and an undo that brings the call back
        // gets them back too.
        if Some(scene_id) == self.audible_scene
            && let Some(revision) = self.visual_revision
        {
            self.install_virtual_rows(revision);
        }
    }

    pub(super) fn handle_editor_effect(
        &mut self,
        effect: EditorEffect,
    ) -> Result<(), RuntimeError> {
        match effect {
            EditorEffect::Evaluate { revision, source } => {
                self.begin_evaluation_feedback();
                #[cfg(feature = "hydra")]
                {
                    self.generator_preview_pending = false;
                }
                let source = Arc::<str>::from(source.to_string());
                // Update on a prebake tab keeps the setup and runs it. It
                // installs no score, so none of what follows applies.
                if let Some(scope) = self.current_prebake() {
                    self.update_prebake(scope, revision, source);
                    return Ok(());
                }
                let update = DeferredScoreUpdate {
                    scene: self.scenes.current().id,
                    revision,
                    source,
                    request: std::mem::take(&mut self.next_evaluation),
                    explicit: true,
                    is_replay: self.current_replay().is_some(),
                    write_scene: true,
                    source_kind: "update",
                };
                match self.prepare_prebakes_for_score(update) {
                    PrebakePreparation::Ready(update) => {
                        self.finish_score_update(update, false);
                    }
                    PrebakePreparation::Queued | PrebakePreparation::Refused => {}
                }
            }
            EditorEffect::Stop => {
                self.evaluation_feedback = None;
                if self.piano.open {
                    self.silence_piano();
                }
                self.pending_evaluation = None;
                self.deferred_score_update = None;
                self.stop_replays();
                // A stop is a stop: the engine cancels the armed launch, and
                // nothing here should keep counting down to it.
                self.launch_arming.cancel();
                self.next_evaluation = LaunchRequest::default();
                // A stop for a transport already stopped has nothing to
                // stop: the engine word would only come back as a second
                // settle, which resets the advisories and discards the
                // visual update the held frame is showing - a flicker on a
                // picture at rest. An update already sent is on its way to
                // playing, and only the engine's stop cancels it.
                let mut said: Option<String> = None;
                if self.is_playing()
                    || self.is_stopping()
                    || self.stop_requested
                    || !self.inflight.is_empty()
                {
                    self.log
                        .push(LogLevel::Debug, "transport", "stop - the set goes quiet");
                    // The snapshot can trail the key by a frame. The local flag
                    // makes even two rapid presses distinct: first drain, second
                    // cut every remaining voice and effect tail now.
                    let cutting = self.stop_requested || self.is_stopping();
                    // Is what is stopping the set at all? A stop of a tape
                    // being heard again, or of a preview sounding under the
                    // score, is not an event of the set the recorder is
                    // writing, so it must not grow that tape.
                    let stopping_the_set = self.replay_view.is_none();
                    #[cfg(feature = "hydra")]
                    let stopping_the_set = stopping_the_set && self.snippet_preview.is_none();
                    // A move that played goes on the tape before the stop.
                    if stopping_the_set {
                        self.flush_tape_gestures();
                    }
                    // The worker stops on an atomic now; the snapshot that says so
                    // arrives up to 100ms later. Forgetting here means a Stop
                    // followed immediately by Update restarts, instead of the
                    // update being read as redundant against a score that is
                    // already on its way out.
                    self.installed_revision = None;
                    self.stop_requested = true;
                    // Scheduling stops on the first press even while existing
                    // voices and effects drain. Freeze the transport picture at
                    // that instant so the cycle counter and beat light do not
                    // imply that the score is still advancing through its tail.
                    self.visual.stop();
                    if cutting {
                        self.worker.force_stop();
                    } else {
                        self.worker.request_stop();
                    }
                    // What a stop installs is silence; the tape says so where
                    // it happened, so a replay goes quiet there too.
                    if !cutting && stopping_the_set && self.recorder.is_some() {
                        let at = self.recorder_started.elapsed().as_secs_f64();
                        if let Some(recorder) = self.recorder.as_mut() {
                            recorder.record_save_via(
                                at,
                                SaveStatus::Installed,
                                rustel_runtime::session_log::STOP_SOURCE,
                                None,
                                Some("stop"),
                            );
                        }
                    }
                    said = Some(if cutting {
                        "stopping now".to_owned()
                    } else {
                        format!(
                            "stopping - letting the tail ring out ({} again cuts it)",
                            self.keybinds.hint(BindAction::Stop)
                        )
                    });
                } else if self.preview_armed.is_some() {
                    // The browser's audition sounds under its own voice, not
                    // the transport: its stop still says the word, though the
                    // engine's transport has nothing to stop. The silence
                    // below is the whole of the work, and a second press
                    // finds nothing left to cut.
                    said = Some(format!(
                        "stopping - letting the tail ring out ({} again cuts it)",
                        self.keybinds.hint(BindAction::Stop)
                    ));
                }
                // The same window: a preview was playing under a score
                // that is on its way out, so there is nothing to put back
                // and nothing to hang the next one on.
                #[cfg(feature = "hydra")]
                self.end_snippet_audition();
                // A stop is a stop, and that includes the sample sounding
                // under the browser. The audition has no transport of its
                // own, so the stop silences it here. The browser draws its
                // progress from the clock that started the audition, and
                // that clock would otherwise keep counting through the
                // silence.
                self.silence_preview();
                if let Some(said) = said {
                    self.status = said;
                }
            }
        }
        Ok(())
    }

    pub(super) fn moment(&self) -> HistoryMoment {
        HistoryMoment(self.started.elapsed().as_millis() as u64)
    }

    /// Whether the focused text is mini-notation (`--mini`) and no JavaScript.
    pub(super) fn holds_mini_notation(&self) -> bool {
        self.options.mini && self.scenes.current().is_score()
    }

    /// Format the selected line(s) expanded best-effort to their enclosing
    /// statement root with the configured formatting rules.
    ///
    /// Applies as one undoable edit without evaluating, preserves the caret's
    /// logical line and column, and refuses syntax errors without changing text.
    pub(super) fn format_current_selection(&mut self) {
        if self.holds_mini_notation() {
            self.status = "cannot format: the score is mini-notation".into();
            self.dirty_frame = true;
            return;
        }
        let scene_id = self.scenes.current().id;
        let source = self.scenes.current().editor.source();
        let range = self.scenes.current().editor.primary_selection().ordered();
        let options = self.ui_settings.format.options;
        match rustel_runtime::format_selection(&source, range.start.0..range.end.0, &options) {
            Ok(None) => {
                self.status = "nothing to format on this line".into();
                self.dirty_frame = true;
            }
            Ok(Some(edit)) if source.get(edit.range.clone()) == Some(edit.replacement.as_str()) => {
                self.status = "already formatted".into();
                self.dirty_frame = true;
            }
            Ok(Some(edit)) => {
                if self.apply_format_edit(scene_id, &source, edit) {
                    self.status = "formatted".into();
                }
                self.dirty_frame = true;
            }
            Err(diag) => {
                self.status = format!("cannot format: {}", diag.message);
                self.dirty_frame = true;
            }
        }
    }

    /// Format the focused score or prebake before saving when `format_on_save`
    /// is enabled. Silently leaves unparseable text untouched so a syntax error
    /// never blocks saving work in progress.
    pub(super) fn format_current_for_save(&mut self) -> bool {
        if !self.ui_settings.format.format_on_save {
            return false;
        }
        let scene = self.scenes.current();
        if scene.is_replay() || self.holds_mini_notation() {
            return false;
        }
        let scene_id = scene.id;
        let source = scene.editor.source();
        let options = self.ui_settings.format.options;
        let Ok(formatted) = rustel_runtime::format_score(&source, &options) else {
            return false;
        };
        if formatted == source {
            return false;
        }
        self.apply_format_edit(
            scene_id,
            &source,
            rustel_runtime::FormatEdit {
                range: 0..source.len(),
                replacement: formatted,
            },
        )
    }

    fn apply_format_edit(
        &mut self,
        scene_id: SceneId,
        previous_source: &str,
        edit: rustel_runtime::FormatEdit,
    ) -> bool {
        let moment = self.moment();
        let Some(entry) = self.scenes.get_mut(scene_id) else {
            return false;
        };
        let caret = entry
            .editor
            .primary_selection()
            .head
            .0
            .min(previous_source.len());
        let (line, col) = line_and_column_at(previous_source, caret);
        let before = entry.editor.revision();
        let ok = entry
            .editor
            .dispatch(
                Command::ReplaceRange {
                    from: ByteOffset(edit.range.start),
                    to: ByteOffset(edit.range.end),
                    text: edit.replacement,
                },
                moment,
                &mut *self.clipboard,
            )
            .is_ok();
        if !ok {
            return false;
        }
        let updated = entry.editor.source();
        let restored_offset = offset_for_line_and_column(&updated, line, col);
        let _ = entry
            .editor
            .set_selection(crate::editor::Selection::caret(ByteOffset(restored_offset)));
        let _ = entry.editor.normalize_after_input();
        self.after_edit(scene_id, before, false);
        true
    }
}

fn line_and_column_at(text: &str, offset: usize) -> (usize, usize) {
    let mut safe = offset.min(text.len());
    while safe > 0 && !text.is_char_boundary(safe) {
        safe -= 1;
    }
    let before = &text[..safe];
    let line = before.bytes().filter(|byte| *byte == b'\n').count();
    let line_start = before.rfind('\n').map_or(0, |at| at + 1);
    let col = before[line_start..].chars().count();
    (line, col)
}

fn offset_for_line_and_column(text: &str, target_line: usize, target_col: usize) -> usize {
    let mut line_start = 0usize;
    for (current_line, segment) in text.split_inclusive('\n').enumerate() {
        if current_line == target_line {
            let line = segment.trim_end_matches(['\r', '\n']);
            let mut offset = line_start;
            for (count, ch) in line.chars().enumerate() {
                if count >= target_col {
                    break;
                }
                offset += ch.len_utf8();
            }
            return offset;
        }
        line_start += segment.len();
    }
    text.len()
}

/// Whether a command changes the document - the ones that, arriving while a
/// panel holds the keyboard, mean the score has been typed into and focus
/// belongs there again.
pub(super) fn edits_document(command: &Command) -> bool {
    matches!(
        command,
        Command::InsertText(_)
            | Command::ReplaceRange { .. }
            | Command::PasteText(_)
            | Command::Newline
            | Command::Indent
            | Command::Outdent
            | Command::DeleteBackward
            | Command::DeleteForward
            | Command::DeleteWordBackward
            | Command::DeleteWordForward
            | Command::ToggleComment
            | Command::Cut
            | Command::Paste
            | Command::Undo
            | Command::Redo
    )
}

#[cfg(test)]
mod tests {
    mod editing {
        //! Tests for `app/editing.rs`.

        use crate::app::*;
        use crate::editor::MemoryClipboard;

        /// In Vim a panel field typing in Insert shows the bar, whatever mode
        /// the score rests in, and Command shows the block. Default editing
        /// keeps the theme's shape.
        #[test]
        fn a_panel_field_in_vim_insert_shows_the_bar_caret() {
            use crate::app::tests::support::{plain_app, press};
            use crate::terminal::CaretShape;
            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, _scene) = plain_app(directory.path(), "// one\n");
            app.ui_settings.caret_shape = CaretShape::BlinkingBlock;
            app.ui_settings.editor_keybindings = crate::editor::EditorKeybindings::Vim;
            app.sync_editor_keybindings();
            app.toggle_reference_browse();
            assert!(!app.editor().accepts_typed_text(), "the score is in Normal");
            assert_eq!(app.editor_cursor_shape(), CaretShape::SteadyBlock);

            press(&mut app, KeyCode::Char('i'), KeyModifiers::NONE);
            assert!(app.reference_panel.as_ref().expect("panel").vim_insert());
            assert_eq!(
                app.editor_cursor_shape(),
                CaretShape::SteadyBar,
                "the search types in Insert"
            );

            app.ui_settings.editor_keybindings = crate::editor::EditorKeybindings::Default;
            app.sync_editor_keybindings();
            assert_eq!(
                app.editor_cursor_shape(),
                app.theme.caret_shape(CaretShape::BlinkingBlock),
                "Default keeps the theme's shape"
            );
        }

        /// A client's keys use normal editing with Vim on: what it types at the
        /// end of a line arrives in order, as with Default editing.
        #[test]
        fn a_client_types_in_order_with_vim_on() {
            use crate::app::tests::support::plain_app;
            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, _scene) = plain_app(directory.path(), "ab\n");
            app.ui_settings.editor_keybindings = crate::editor::EditorKeybindings::Vim;
            app.sync_editor_keybindings();
            // At the end of the line, where Normal's caret rule steps back.
            app.editor_mut()
                .set_selection(crate::editor::Selection::caret(crate::editor::ByteOffset(
                    2,
                )))
                .expect("caret");
            for character in "/qq $: s".chars() {
                app.remote_key_event = true;
                let outcome = app.handle_terminal_event(Event::Key(KeyEvent::new(
                    KeyCode::Char(character),
                    KeyModifiers::NONE,
                )));
                app.remote_key_event = false;
                outcome.expect("a client key");
            }
            let source = app.editor().source();
            assert_eq!(source.lines().next(), Some("ab/qq $: s"), "{source}");
            // The next local key acts on the last character typed, as Normal
            // mode reads the caret.
            for key in [KeyCode::Char('i'), KeyCode::Char('Z')] {
                app.handle_terminal_event(Event::Key(KeyEvent::new(key, KeyModifiers::NONE)))
                    .expect("a local key");
            }
            let source = app.editor().source();
            assert_eq!(source.lines().next(), Some("ab/qq $: Zs"), "{source}");
        }

        /// A rendered control is one block: the caret warps over it instead of
        /// resting inside, where it used to silently un-render the widget and
        /// let arrows edit invisible text.
        #[test]
        fn the_caret_warps_over_a_control_instead_of_entering_it() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = crate::app::tests::support::app_over(directory.path());
            let scene = app.scenes.current().id;
            let source = "$: s(\"bd\").velocity(slider(0.5, 0.1, 1))\n";
            app.editor_mut()
                .dispatch(
                    Command::PasteText(source.into()),
                    HistoryMoment(0),
                    &mut MemoryClipboard::default(),
                )
                .expect("seed the score");
            let revision = app.scenes.current().editor.revision();
            app.live_sliders.insert(
                scene,
                LiveSliderSet {
                    revision,
                    sliders: rustel_runtime::ui_events::literal_sliders(
                        &app.scenes.current().editor.source(),
                    ),
                },
            );
            let call = app
                .scenes
                .current()
                .editor
                .source()
                .find("slider(")
                .unwrap();
            // The pill covers `slider(` alone; the numbers stay text.
            let end = call + "slider(".len();

            // Stand just before the call and step Right: the caret lands after
            // the whole block, not one byte into it.
            app.editor_mut()
                .set_selection(crate::editor::Selection::caret(ByteOffset(call)))
                .expect("place caret");
            app.dispatch_editor(Command::Move {
                motion: crate::editor::Motion::Right,
                extend: false,
            })
            .expect("move");
            assert_eq!(
                app.editor().primary_selection().head.0,
                end,
                "Right warps to the far edge"
            );

            // And Left from there warps straight back.
            app.dispatch_editor(Command::Move {
                motion: crate::editor::Motion::Left,
                extend: false,
            })
            .expect("move");
            assert_eq!(
                app.editor().primary_selection().head.0,
                call,
                "Left warps back to the near edge"
            );

            // At either edge the control still answers the keyboard nudge.
            assert!(app.nudge_slider_at_caret(1.0), "nudge from the near edge");
            app.editor_mut()
                .set_selection(crate::editor::Selection::caret(ByteOffset(end)))
                .expect("place caret");
            assert!(app.nudge_slider_at_caret(-1.0), "nudge from the far edge");
        }

        /// `bd*hh` is also JavaScript, and `bd:sd` reads as a lane.
        #[test]
        fn mini_notation_is_not_formatted_or_stacked() {
            use crate::app::tests::support::plain_app;

            let directory = tempfile::tempdir().expect("temp dir");
            let initial = "bd:sd*hh\nhh:cp";
            let (mut app, _scene) = plain_app(directory.path(), "");
            app.options.mini = true;
            app.scenes.current_mut().editor = crate::editor::Editor::new(initial).expect("editor");
            app.ui_settings.format.format_on_save = true;
            app.dispatch_editor(Command::SelectAll).expect("select all");
            assert!(!app.smart_action_offers());
            app.dispatch_bind_action(BindAction::Format, false)
                .expect("format");
            assert_eq!(app.status, "cannot format: the score is mini-notation");
            assert!(!app.format_current_for_save());
            assert_eq!(app.editor().source(), initial);
        }

        #[test]
        fn format_targets_selected_root_is_undoable_and_supports_format_on_save() {
            use crate::app::tests::support::plain_app;
            use crate::menu::MenuAction;
            use rustel_runtime::{ChainStyle, LaneSpacing};

            let directory = tempfile::tempdir().expect("temp dir");
            let initial = "$: s(\"bd*4\").gain(.8).lpf(1200)\n$: s(\"hh*8\").gain(.4)";
            let (mut app, _scene) = plain_app(directory.path(), "");
            app.scenes.current_mut().editor = crate::editor::Editor::new(initial).expect("editor");
            app.ui_settings.format.options.chain_style = ChainStyle::Multiline;
            app.ui_settings.format.options.blank_lines_between_lanes = LaneSpacing::One;
            let installs = app.next_request_id;

            // Bare caret on line 1 formats ONLY lane 1, leaving lane 2 untouched.
            app.editor_mut()
                .set_selection(crate::editor::Selection::caret(ByteOffset(0)))
                .expect("caret on lane 1");
            app.dispatch_menu_action(MenuAction::Format)
                .expect("format via menu");
            assert_eq!(app.status, "formatted");
            assert_eq!(
                app.next_request_id, installs,
                "formatting does not evaluate"
            );
            assert_eq!(
                app.editor().source(),
                "$: s(\"bd*4\")\n  .gain(.8)\n  .lpf(1200)\n$: s(\"hh*8\").gain(.4)"
            );

            // Second press on the same lane is a clean no-op.
            app.dispatch_bind_action(BindAction::Format, false)
                .expect("format via bind action");
            assert_eq!(app.status, "already formatted");

            // One Undo restores the original score verbatim.
            app.dispatch_editor(Command::Undo).expect("undo");
            assert_eq!(app.editor().source(), initial);

            // Select All + Format formats the entire score.
            app.dispatch_editor(Command::SelectAll).expect("select all");
            app.dispatch_bind_action(BindAction::Format, false)
                .expect("format full score");
            let full_formatted =
                "$: s(\"bd*4\")\n  .gain(.8)\n  .lpf(1200)\n\n$: s(\"hh*8\")\n  .gain(.4)\n";
            assert_eq!(app.editor().source(), full_formatted);

            // Undo back and check format_on_save formats the whole saved score.
            app.dispatch_editor(Command::Undo).expect("undo");
            assert_eq!(app.editor().source(), initial);
            app.ui_settings.format.format_on_save = true;
            app.save_scene();
            app.wait_for_saves();
            assert_eq!(app.editor().source(), full_formatted);
            let on_disk = std::fs::read_to_string(&app.scenes.current().path).expect("read saved");
            assert_eq!(on_disk, full_formatted);

            // Blank line reports nothing to format without changing text.
            let with_blank = "$: s(\"bd\")\n\n$: s(\"hh\")\n";
            app.scenes.current_mut().editor =
                crate::editor::Editor::new(with_blank).expect("editor");
            let blank_at = with_blank.find("\n\n").unwrap() + 1;
            app.editor_mut()
                .set_selection(crate::editor::Selection::caret(ByteOffset(blank_at)))
                .expect("caret on blank");
            app.format_current_selection();
            assert_eq!(app.status, "nothing to format on this line");
            assert_eq!(app.editor().source(), with_blank);

            // Syntax error on the selected root is refused without modifying the buffer.
            let broken = "$: s(\"bd\"";
            app.scenes.current_mut().editor = crate::editor::Editor::new(broken).expect("editor");
            app.format_current_selection();
            assert!(app.status.starts_with("cannot format:"), "{}", app.status);
            assert_eq!(app.editor().source(), broken);
        }
    }
}
