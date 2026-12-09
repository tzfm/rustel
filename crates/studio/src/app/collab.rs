//! Shared sessions in Studio (Flok today), and Web-Strudel compatibility.
//!
//! A scene in a session edits the session's shared text. Its text, its
//! caret and its evaluations go to the others, and theirs come back. The
//! scene's undo is the session's, so it undoes only this person's edits.
//! Closing the scene's tab leaves the session.

use std::time::Duration;

use ratatui::style::Color;
use rustel_transpiler::Language;

use super::*;
use crate::collab::{ByteEdit, CollabEvent, CollabStatus, Platform, Session};
use crate::editor::{ByteOffset, Edit, EditOrigin, Revision, SharedStep, Transaction};
use crate::view::{CollabChip, PeerMark};

/// Why an evaluation is being installed: one someone else sent.
pub(super) const FROM_THE_ROOM: &str = "session";

/// How long an evaluation from the session waits for its text to arrive.
/// The text and the evaluation can travel apart, so the evaluation can
/// come first.
const TEXT_WAIT: Duration = Duration::from_secs(1);

/// The longest name the others see on a caret.
const MAX_NAME_CHARS: usize = 32;

/// A scene in a shared session.
pub(super) struct SharedScene {
    pub(super) session: Box<dyn Session>,
    /// The editor revision the session has, so only new text is sent.
    pushed: Option<Revision>,
    /// An evaluation from the session, waiting for its text: who, what, when.
    heard: Option<(String, String, Instant)>,
    /// The caret the session was last told, in editor bytes.
    caret: Option<(usize, usize)>,
}

/// What the name prompt joins once a name is confirmed.
#[derive(Clone, Debug)]
pub(super) enum PendingSession {
    /// A room name or link someone gave.
    Join(String),
    /// A new room this Studio starts.
    New(String),
}

impl App {
    /// The platform new sessions use, from the settings.
    pub(super) fn collab_platform(&self) -> &'static dyn Platform {
        crate::collab::platform(self.prefs.collab_platform.as_deref().unwrap_or_default())
    }

    /// The server new sessions use: the one in the settings, else the
    /// platform's own.
    pub(super) fn collab_server(&self) -> String {
        self.prefs
            .collab_server
            .clone()
            .filter(|server| !server.trim().is_empty())
            .unwrap_or_else(|| self.collab_platform().default_server().to_owned())
    }

    /// The settings' room server: an address of a server of the platform's
    /// kind, such as one you run yourself, or empty for the platform's own.
    pub(super) fn choose_room_server(&mut self, text: &str) {
        let text = text.trim().trim_end_matches('/');
        if !text.is_empty() && !text.starts_with("https://") && !text.starts_with("http://") {
            if let Some((_, picker)) = self.set_prompt.as_mut() {
                picker.error = Some("a server address starts with https:// or http://".into());
            }
            return;
        }
        let platform = self.collab_platform();
        self.prefs.collab_server =
            (!text.is_empty() && text != platform.default_server()).then(|| text.to_owned());
        self.save_prefs_soon();
        self.close_set_prompt();
        self.status = format!("new shared sessions are made on {}", self.collab_server());
        self.dirty_frame = true;
    }

    /// Step the settings' room platform to the next one this build has. A
    /// new platform starts on its own public server.
    pub(super) fn next_room_platform(&mut self) {
        let platforms = crate::collab::PLATFORMS;
        if platforms.len() < 2 {
            self.status = format!(
                "{} is the one shared session platform in this build",
                self.collab_platform().name()
            );
            self.dirty_frame = true;
            return;
        }
        let current = self.collab_platform().id();
        let at = platforms
            .iter()
            .position(|platform| platform.id() == current)
            .unwrap_or(0);
        let next = platforms[(at + 1) % platforms.len()];
        self.prefs.collab_platform = Some(next.id().to_owned());
        self.prefs.collab_server = None;
        self.save_prefs_soon();
        self.status = format!("new shared sessions use {}", next.name());
        self.dirty_frame = true;
    }

    /// Whether the active scene is enforcing Web-Strudel / Flok compatibility.
    pub(super) fn is_current_web_strudel_compat(&self) -> bool {
        let scene = self.scenes.current();
        self.scene_is_web_strudel_compat(scene)
    }

    /// Whether `scene` is enforcing Web-Strudel / Flok compatibility.
    pub(super) fn scene_is_web_strudel_compat(&self, scene: &super::super::scenes::Scene) -> bool {
        scene.web_strudel_compat || self.collab_sessions.contains_key(&scene.id)
    }

    /// Whether the active scene is in a shared session.
    pub(super) fn is_current_flok_collab(&self) -> bool {
        self.collab_sessions.contains_key(&self.scenes.current().id)
    }

    /// Whether the active `.strudel` scene uses any Rustel-only feature
    /// (causing the top-right dialect pill to display `rustel` instead of `strudel`).
    pub(super) fn current_scene_uses_rustel_dialect(&self) -> bool {
        let scene = self.scenes.current();
        if !scene.is_score() || scene.language() != Language::Strudel {
            return false;
        }
        let revision = scene.editor.revision();
        if let Some((id, at, rustel)) = self.dialect.get()
            && id == scene.id
            && at == revision
        {
            return rustel;
        }
        let rustel = rustel_runtime::lint::uses_rustel_only_features(
            &scene.editor.source(),
            Language::Strudel,
        );
        self.dialect.set(Some((scene.id, revision, rustel)));
        rustel
    }

    /// The scene strip's badge for a scene in a session.
    pub(super) fn collab_chip_for(&self, id: SceneId) -> Option<CollabChip> {
        let shared = self.collab_sessions.get(&id)?;
        Some(CollabChip {
            people: shared.session.peers().len() + 1,
            connected: *shared.session.status() == CollabStatus::Connected,
        })
    }

    /// The header's short tag for the active scene's session. Who is in it
    /// is the session panel's to list.
    pub(super) fn current_collab_header_label(&self) -> Option<String> {
        let shared = self.collab_sessions.get(&self.scenes.current().id)?;
        let platform = shared.session.platform().name();
        Some(match shared.session.status() {
            CollabStatus::Connecting => format!("{platform} · connecting…"),
            CollabStatus::Connected => {
                let count = shared.session.peers().len() + 1;
                let noun = if count == 1 { "person" } else { "people" };
                format!("{platform} · {count} {noun}")
            }
            CollabStatus::Reconnecting(_) => format!("{platform} · reconnecting…"),
        })
    }

    /// The carets in a scene's session for the editor: the others', and
    /// this person's own name under their caret, as Flok shows it.
    pub(super) fn peer_marks_for(&self, scene: SceneId) -> Vec<PeerMark> {
        let Some(shared) = self.collab_sessions.get(&scene) else {
            return Vec::new();
        };
        let mut marks = shared
            .session
            .peers()
            .iter()
            .filter_map(|peer| {
                let (anchor, head) = peer.caret?;
                Some(PeerMark {
                    name: peer.name.clone(),
                    colour: hex_colour(&peer.colour).unwrap_or(Color::Cyan),
                    anchor,
                    head,
                    own: false,
                })
            })
            .collect::<Vec<_>>();
        if shared.session.is_joined()
            && let Some(own) = self.scenes.get(scene)
        {
            let (name, colour) = shared.session.me();
            let selection = own.editor.primary_selection();
            marks.push(PeerMark {
                name: name.to_owned(),
                colour: hex_colour(colour).unwrap_or(Color::Cyan),
                anchor: selection.anchor.0,
                head: selection.head.0,
                own: true,
            });
        }
        marks
    }

    /// The room of the score selected in the set panel, for its details.
    pub(super) fn set_panel_room(&self) -> Option<crate::set_panel::RoomDetails> {
        let id = self.set_panel.as_ref()?.selected_file()?.open?;
        let shared = self.collab_sessions.get(&id)?;
        let session = &shared.session;
        let mut summary = vec![session.platform().name().to_owned()];
        summary.push(match session.status() {
            CollabStatus::Connecting => "connecting…".to_owned(),
            CollabStatus::Connected => "connected".to_owned(),
            CollabStatus::Reconnecting(_) => "reconnecting…".to_owned(),
        });
        summary.extend(
            session
                .details()
                .into_iter()
                .map(|(label, value)| format!("{label} {value}")),
        );
        let person = |name: &str, colour: &str, you: bool| crate::set_panel::RoomPerson {
            name: name.to_owned(),
            colour: hex_colour(colour).unwrap_or(Color::Cyan),
            you,
        };
        let (name, colour) = session.me();
        let mut people = vec![person(name, colour, true)];
        people.extend(
            session
                .peers()
                .iter()
                .map(|peer| person(&peer.name, &peer.colour, false)),
        );
        Some(crate::set_panel::RoomDetails {
            summary: summary.join(" · "),
            link: session.link().to_owned(),
            people,
        })
    }

    /// Synchronize the open Reference / Autocomplete panel with the active
    /// scene's Web-Strudel compatibility mode.
    pub(super) fn sync_reference_compat(&mut self) {
        let compat = self.is_current_web_strudel_compat();
        if let Some(panel) = self.reference_panel.as_mut()
            && panel.web_strudel_compat != compat
        {
            panel.web_strudel_compat = compat;
            panel.refresh(&self.reference);
        }
    }

    /// Start a session of one's own: a new room on the configured server,
    /// whose link the others need. No browser has to open it.
    pub(super) fn new_collab_session(&mut self) {
        let room = self.collab_platform().new_room();
        self.pending_session = Some(PendingSession::New(room));
        self.open_set_prompt(SetPrompt::FlokName);
    }

    /// The room is named: ask who is joining. The name asked last time is
    /// offered, and Enter takes it.
    pub(super) fn ask_flok_name(&mut self, raw: &str) -> Result<(), String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err("type a session name or link".into());
        }
        // Checked here, where the room can still be retyped.
        self.collab_platform().check(&self.collab_server(), raw)?;
        self.pending_session = Some(PendingSession::Join(raw.to_owned()));
        self.open_set_prompt(SetPrompt::FlokName);
        Ok(())
    }

    /// The name is confirmed: remember it for next time and join.
    pub(super) fn join_flok_as(&mut self, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("type the name the others see on your caret".into());
        }
        if name.chars().count() > MAX_NAME_CHARS || name.chars().any(char::is_control) {
            return Err(format!(
                "a name is at most {MAX_NAME_CHARS} characters, on one line"
            ));
        }
        let pending = self
            .pending_session
            .clone()
            .ok_or_else(|| "no session to join - pick Join session again".to_owned())?;
        let (room, new) = match pending {
            PendingSession::Join(room) => (room, false),
            PendingSession::New(room) => (room, true),
        };
        self.join_collab(&room, name.to_owned())?;
        self.pending_session = None;
        if self.prefs.flok_name.as_deref() != Some(name) {
            self.prefs.flok_name = Some(name.to_owned());
            self.save_prefs_soon();
        }
        if new {
            self.copy_flok_link();
        }
        Ok(())
    }

    /// Join a room, by name or link, as `name`.
    fn join_collab(&mut self, room: &str, name: String) -> Result<(), String> {
        let platform = self.collab_platform();
        let server = self.collab_server();
        // The session's text replaces the scene's, so only a clean, empty
        // Strudel scene is reused. Anything else gets a new scene.
        let reuse_current = {
            let current = self.scenes.current();
            current.is_score()
                && current.language() == Language::Strudel
                && !current.dirty
                && current.editor.source().trim().is_empty()
                && !self.collab_sessions.contains_key(&current.id)
        };
        if !reuse_current && self.scenes.score_count() >= super::super::scenes::MAX_SCENES {
            return Err(format!(
                "the set already has {} scenes - close one to join a session",
                super::super::scenes::MAX_SCENES
            ));
        }
        let session = platform.join(&server, room, name)?;
        if !reuse_current {
            let before = self.scenes.current().id;
            self.new_scene(false);
            // The room's text replaces the scene's: never another scene's.
            if self.scenes.current().id == before {
                session.leave();
                return Err(format!(
                    "could not open a scene for the shared session: {}",
                    self.status
                ));
            }
            if self.scenes.current().language() != Language::Strudel {
                self.set_scene_language(Language::Strudel);
            }
        }
        let scene_id = self.scenes.current().id;
        let link = session.link().to_owned();
        if let Some(scene) = self.scenes.get_mut(scene_id) {
            scene.web_strudel_compat = true;
            scene.editor.share_history(true);
        }
        self.collab_sessions.insert(
            scene_id,
            SharedScene {
                session,
                pushed: None,
                heard: None,
                caret: None,
            },
        );
        self.sync_reference_compat();
        self.lint_pending = true;
        self.last_edit_at = Instant::now();
        self.log.push(
            LogLevel::Info,
            "session",
            format!("joining {} {link}", platform.name()),
        );
        self.status = format!("joining {link}");
        self.dirty_frame = true;
        Ok(())
    }

    /// Whether closing the scene `id` must ask first: it leaves a room,
    /// which the others notice. The second close in a row confirms, and
    /// the room is left once the tab has really closed.
    pub(super) fn closing_leaves_session(&mut self, id: SceneId) -> bool {
        if !self.collab_sessions.contains_key(&id) || self.leave_answer == Some(id) {
            return false;
        }
        self.leave_armed = Some(id);
        let platform = self
            .collab_sessions
            .get(&id)
            .map_or("the", |shared| shared.session.platform().name());
        self.status = format!(
            "{} again closes this tab and leaves the {platform} session · the others keep playing",
            self.keybinds.hint(BindAction::CloseScene)
        );
        self.dirty_frame = true;
        true
    }

    /// Open the active scene's session on the web, to watch it or share it.
    /// Without a desktop the link goes to the clipboard.
    pub(super) fn open_flok_room(&mut self) {
        match self.current_session_link() {
            Some(link) if link.starts_with("http") => {
                self.reveal_target(RevealTarget::Url(link));
            }
            Some(_) => {
                self.status = "this session's server has no web page".into();
                self.dirty_frame = true;
            }
            None => self.say_not_in_session(),
        }
    }

    /// Put the active scene's session link on the clipboard, to send it.
    pub(super) fn copy_flok_link(&mut self) {
        let Some(link) = self.current_session_link() else {
            self.say_not_in_session();
            return;
        };
        self.status = match self.clipboard.set_text(link.clone()) {
            Ok(()) => format!("copied {link} - send it to the others"),
            Err(error) => format!("could not copy the link ({error}): {link}"),
        };
        self.dirty_frame = true;
    }

    fn current_session_link(&self) -> Option<String> {
        self.collab_sessions
            .get(&self.scenes.current().id)
            .map(|shared| shared.session.link().to_owned())
    }

    fn say_not_in_session(&mut self) {
        self.status = "this scene is not in a session".into();
        self.dirty_frame = true;
    }

    /// Toggle local Web-Strudel compatibility mode on the active `.strudel` scene.
    pub(super) fn toggle_web_strudel_compat(&mut self) {
        let scene_id = self.scenes.current().id;
        if self.collab_sessions.contains_key(&scene_id) {
            self.status = "Web-Strudel compat stays on in a session".into();
            self.dirty_frame = true;
            return;
        }
        let Some(scene) = self.scenes.get_mut(scene_id) else {
            return;
        };
        if !scene.is_score() || scene.language() != Language::Strudel {
            self.status = "Web-Strudel compat applies to .strudel scenes".into();
            self.dirty_frame = true;
            return;
        }
        scene.web_strudel_compat = !scene.web_strudel_compat;
        let on = scene.web_strudel_compat;
        self.sync_reference_compat();
        self.lint_pending = true;
        self.status = if on {
            "Web-Strudel compat on - Rustel-only calls are flagged".into()
        } else {
            "Web-Strudel compat off".into()
        };
        self.dirty_frame = true;
    }

    /// Leave the room of a scene that is gone.
    pub(super) fn detach_collab_scene(&mut self, id: SceneId) {
        if let Some(shared) = self.collab_sessions.remove(&id) {
            let link = shared.session.link().to_owned();
            shared.session.leave();
            self.log
                .push(LogLevel::Info, "session", format!("left {link}"));
        }
    }

    /// A close that asked was answered with something else: say so, as a
    /// quit that was called off does.
    pub(super) fn call_off_leave(&mut self, asked: SceneId) {
        let still_open = self.scenes.get(asked).is_some();
        if self.leave_armed.is_none() && still_open && self.collab_sessions.contains_key(&asked) {
            self.status = "still in the shared session".into();
            self.dirty_frame = true;
        }
    }

    /// Send what this person did to the sessions, and apply what the others
    /// did. Called every frame. It never waits on the network.
    pub(super) fn pump_collab(&mut self) {
        if self.collab_sessions.is_empty() {
            return;
        }
        let ids: Vec<SceneId> = self.collab_sessions.keys().copied().collect();
        let mut changed = false;
        for id in ids {
            if self.scenes.get(id).is_none() {
                self.detach_collab_scene(id);
                continue;
            }
            self.send_local(id);
            let events = match self.collab_sessions.get_mut(&id) {
                Some(shared) => shared.session.poll(),
                None => continue,
            };
            for event in events {
                changed = true;
                self.take_collab_event(id, event);
            }
            self.play_heard_evaluation(id);
        }
        if changed {
            self.dirty_frame = true;
        }
    }

    /// This person's text, caret and undos, before anything remote lands:
    /// remote edits are placed in the text the session already has.
    fn send_local(&mut self, id: SceneId) {
        let (Some(scene), Some(shared)) =
            (self.scenes.get_mut(id), self.collab_sessions.get_mut(&id))
        else {
            return;
        };
        let steps = scene.editor.take_shared_steps();
        if !shared.session.is_joined() {
            return;
        }
        let revision = scene.editor.revision();
        if shared.pushed != Some(revision) {
            shared.session.push_text(&scene.editor.source());
            shared.pushed = Some(revision);
        }
        let selection = scene.editor.primary_selection();
        let caret = (selection.anchor.0, selection.head.0);
        if shared.caret != Some(caret) {
            shared.caret = Some(caret);
            shared.session.push_caret(caret.0, caret.1);
        }
        let mut edits = Vec::new();
        for step in steps {
            let undone = match step {
                SharedStep::Undo => shared.session.undo(),
                SharedStep::Redo => shared.session.redo(),
            };
            edits.extend(undone.unwrap_or_default());
        }
        self.apply_room_edits(id, edits);
    }

    fn take_collab_event(&mut self, id: SceneId, event: CollabEvent) {
        let link = match self.collab_sessions.get(&id) {
            Some(shared) => shared.session.link().to_owned(),
            None => return,
        };
        match event {
            CollabEvent::Status(CollabStatus::Connected) => {
                self.log
                    .push(LogLevel::Info, "session", format!("connected to {link}"));
            }
            CollabEvent::Status(CollabStatus::Reconnecting(reason)) => {
                self.log.push(
                    LogLevel::Warn,
                    "session",
                    format!("lost {link}: {reason} - reconnecting"),
                );
            }
            CollabEvent::Status(CollabStatus::Connecting) | CollabEvent::Peers => {}
            CollabEvent::Joined(text) => {
                self.take_room_text(id, &text);
                let name = self
                    .collab_sessions
                    .get(&id)
                    .map(|shared| shared.session.me().0.to_owned())
                    .unwrap_or_default();
                self.log.push(
                    LogLevel::Info,
                    "session",
                    format!("joined {link} as {name}"),
                );
                if self.scenes.current().id == id && !self.status.starts_with("copied ") {
                    self.status = format!("in {link} as {name}");
                }
            }
            CollabEvent::Edits(edits) => self.apply_room_edits(id, edits),
            CollabEvent::Evaluated { user, body } => {
                if let Some(shared) = self.collab_sessions.get_mut(&id) {
                    shared.heard = Some((user, body, Instant::now()));
                }
            }
        }
    }

    /// Put text from the room into the scene, each edit where it was made.
    /// An edit the editor cannot place starts the scene over from the
    /// room's whole text, so the two never drift apart.
    fn apply_room_edits(&mut self, id: SceneId, edits: Vec<ByteEdit>) {
        if edits.is_empty() {
            return;
        }
        let moment = self.moment();
        let Some(scene) = self.scenes.get_mut(id) else {
            return;
        };
        let mut placed = true;
        for edit in edits {
            let transaction = Transaction {
                edits: vec![Edit {
                    range: ByteOffset(edit.at)..ByteOffset(edit.at + edit.delete),
                    insert: edit.insert,
                }],
                selection_after: None,
                origin: EditOrigin::Programmatic,
            };
            if scene.editor.apply_transaction(transaction, moment).is_err() {
                placed = false;
                break;
            }
        }
        if !placed {
            let text = self
                .collab_sessions
                .get(&id)
                .map(|shared| shared.session.text().to_owned())
                .unwrap_or_default();
            self.log.push(
                LogLevel::Warn,
                "session",
                "an edit from the session did not fit here - took the session's whole text",
            );
            self.take_room_text(id, &text);
            return;
        }
        self.after_room_text(id);
    }

    /// Replace the scene's text with the room's. The caret stays where it
    /// was when that is still a place in the text, else goes to the start.
    fn take_room_text(&mut self, id: SceneId, text: &str) {
        let moment = self.moment();
        let Some(scene) = self.scenes.get_mut(id) else {
            return;
        };
        let length = scene.editor.document().len_bytes();
        let caret = scene.editor.primary_selection().head.0;
        let caret = if caret <= text.len() && text.is_char_boundary(caret) {
            caret
        } else {
            0
        };
        let replace = |caret: usize| Transaction {
            edits: vec![Edit {
                range: ByteOffset(0)..ByteOffset(length),
                insert: text.to_owned(),
            }],
            selection_after: Some(crate::editor::SelectionSet::single(ByteOffset(caret))),
            origin: EditOrigin::Programmatic,
        };
        // A caret inside a cluster is no place either: the start always is.
        if scene
            .editor
            .apply_transaction(replace(caret), moment)
            .is_err()
            && let Err(error) = scene.editor.apply_transaction(replace(0), moment)
        {
            self.log.push(
                LogLevel::Error,
                "session",
                format!("the session's text did not load: {error}"),
            );
            return;
        }
        self.after_room_text(id);
    }

    /// The bookkeeping after the room changed the scene's text.
    fn after_room_text(&mut self, id: SceneId) {
        let Some(scene) = self.scenes.get_mut(id) else {
            return;
        };
        // A Vim Normal caret must stay on a character after the text moved.
        let _ = scene.editor.normalize_after_input();
        scene.dirty = true;
        let revision = scene.editor.revision();
        // The room has this text: it came from there.
        if let Some(shared) = self.collab_sessions.get_mut(&id) {
            shared.pushed = Some(revision);
        }
        self.invalidate_maps();
        self.rebuild_slider_spans();
        self.lint_pending = true;
        self.submit_lint();
    }

    /// Play what someone evaluated, once their text has arrived. A body that
    /// is not the scene's text, such as a panic's `silence`, plays as sent
    /// once the wait is over.
    fn play_heard_evaluation(&mut self, id: SceneId) {
        let Some(scene) = self.scenes.get(id) else {
            return;
        };
        let Some(shared) = self.collab_sessions.get_mut(&id) else {
            return;
        };
        let Some((_, body, heard_at)) = shared.heard.as_ref() else {
            return;
        };
        let text = scene.editor.source();
        let arrived = text.trim_end() == body.trim_end();
        if !arrived && heard_at.elapsed() < TEXT_WAIT {
            return;
        }
        let Some((user, body, _)) = shared.heard.take() else {
            return;
        };
        let revision = scene.editor.revision();
        let source: Arc<str> = if arrived {
            Arc::from(text)
        } else {
            Arc::from(body)
        };
        if self.scenes.current().id == id {
            self.begin_evaluation_feedback();
            self.status = format!("{user} evaluated");
        }
        self.log
            .push(LogLevel::Info, "session", format!("{user} evaluated"));
        let update = DeferredScoreUpdate {
            scene: id,
            revision,
            source,
            request: LaunchRequest::default(),
            explicit: true,
            is_replay: false,
            // Only the scene's own text is its file's: a panic's `silence`
            // or a block someone played is not.
            write_scene: arrived,
            source_kind: FROM_THE_ROOM,
        };
        if let PrebakePreparation::Ready(update) = self.prepare_prebakes_for_score(update) {
            self.finish_score_update(update, false);
        }
    }

    /// An evaluation this person made in a session's scene plays for
    /// everyone in it, as Flok's own Ctrl+Enter does.
    pub(super) fn share_evaluation(&mut self, scene: SceneId, source: &str, kind: &str) {
        if kind == FROM_THE_ROOM {
            return;
        }
        if let Some(shared) = self.collab_sessions.get_mut(&scene) {
            shared.session.publish_evaluation(source);
        }
    }
}

/// A person's colour as the room gives it, such as `#30bced`.
fn hex_colour(text: &str) -> Option<Color> {
    crate::theme::parse_color(text)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::Modifier;
    use ratatui::widgets::Widget;

    use crate::app::SetPrompt;
    use crate::app::tests::support::app_over;
    use crate::editor::{ByteOffset, Edit, EditOrigin, HistoryMoment, Transaction};
    use crate::reference::{Reference, ReferencePanel, ReferenceView};
    use crate::theme::Theme;

    fn replace_current_source(app: &mut crate::app::App, source: &str) {
        let len = app.scenes.current().editor.source().len();
        let tx = Transaction {
            edits: vec![Edit {
                range: ByteOffset(0)..ByteOffset(len),
                insert: source.to_owned(),
            }],
            selection_after: None,
            origin: EditOrigin::Programmatic,
        };
        app.scenes
            .current_mut()
            .editor
            .apply_transaction(tx, HistoryMoment(1))
            .expect("replace source");
    }

    fn buffer_text(buffer: &Buffer) -> String {
        let mut out = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                out.push_str(buffer.cell((x, y)).expect("cell").symbol());
            }
            out.push('\n');
        }
        out
    }

    /// A room with no network: what Studio sends is dropped, and leaving is
    /// recorded so a test can see it.
    struct QuietRoom {
        left: std::rc::Rc<std::cell::Cell<bool>>,
        status: crate::collab::CollabStatus,
        peers: Vec<crate::collab::Peer>,
    }

    impl crate::collab::Session for QuietRoom {
        fn poll(&mut self) -> Vec<crate::collab::CollabEvent> {
            Vec::new()
        }
        fn push_text(&mut self, _: &str) {}
        fn push_caret(&mut self, _: usize, _: usize) {}
        fn undo(&mut self) -> Option<Vec<crate::collab::ByteEdit>> {
            None
        }
        fn redo(&mut self) -> Option<Vec<crate::collab::ByteEdit>> {
            None
        }
        fn publish_evaluation(&mut self, _: &str) {}
        fn leave(self: Box<Self>) {
            self.left.set(true);
        }
        fn status(&self) -> &crate::collab::CollabStatus {
            &self.status
        }
        fn is_joined(&self) -> bool {
            true
        }
        fn peers(&self) -> &[crate::collab::Peer] {
            &self.peers
        }
        fn me(&self) -> (&str, &str) {
            ("sam", "#30bced")
        }
        fn platform(&self) -> &'static dyn crate::collab::Platform {
            crate::collab::platform("flok")
        }
        fn room(&self) -> &str {
            "jam"
        }
        fn link(&self) -> &str {
            "https://flok.cc/s/jam"
        }
        fn text(&self) -> &str {
            ""
        }
        fn details(&self) -> Vec<(&'static str, String)> {
            vec![("pane", "1".into())]
        }
    }

    fn in_a_room(app: &mut crate::app::App) -> std::rc::Rc<std::cell::Cell<bool>> {
        let left = std::rc::Rc::new(std::cell::Cell::new(false));
        let id = app.scenes.current().id;
        app.collab_sessions.insert(
            id,
            super::SharedScene {
                session: Box::new(QuietRoom {
                    left: left.clone(),
                    status: crate::collab::CollabStatus::Connected,
                    peers: vec![crate::collab::Peer {
                        client: 7,
                        name: "ana".into(),
                        colour: "#ee6352".into(),
                        caret: None,
                    }],
                }),
                pushed: None,
                heard: None,
                caret: None,
            },
        );
        left
    }

    fn press(app: &mut crate::app::App, code: crossterm::event::KeyCode, ctrl: bool) {
        use crossterm::event::{Event, KeyEvent, KeyModifiers};
        let modifiers = if ctrl {
            KeyModifiers::CONTROL
        } else {
            KeyModifiers::NONE
        };
        app.handle_terminal_event(Event::Key(KeyEvent::new(code, modifiers)))
            .expect("key");
    }

    #[test]
    fn closing_a_scene_in_a_room_asks_once_then_leaves() {
        use crossterm::event::KeyCode;
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        app.new_scene(false);
        let id = app.scenes.current().id;
        let left = in_a_room(&mut app);

        press(&mut app, KeyCode::Char('w'), true);
        assert!(app.scenes.get(id).is_some(), "the first close only asks");
        assert!(
            app.status.contains("leaves the Flok session"),
            "{}",
            app.status
        );

        // Anything else calls it off.
        press(&mut app, KeyCode::Right, false);
        press(&mut app, KeyCode::Char('w'), true);
        assert!(
            app.scenes.get(id).is_some(),
            "an answer in between calls it off"
        );

        press(&mut app, KeyCode::Char('w'), true);
        assert!(left.get(), "the second close in a row leaves the room");
        assert!(!app.collab_sessions.contains_key(&id));
    }

    #[test]
    fn hosting_a_room_names_a_new_one_and_asks_who_joins() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        app.new_collab_session();
        assert!(matches!(
            &app.pending_session,
            Some(super::PendingSession::New(room)) if room.starts_with("rustel-")
        ));
        assert!(matches!(app.set_prompt, Some((SetPrompt::FlokName, _))));
    }

    #[test]
    fn the_set_panel_lists_everyone_in_the_selected_scores_room() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        let _left = in_a_room(&mut app);
        app.toggle_set_panel();
        let room = app
            .set_panel_room()
            .expect("the selected score is in a room");
        assert_eq!(room.summary, "Flok · connected · pane 1");
        assert_eq!(room.link, "https://flok.cc/s/jam");
        let names: Vec<_> = room
            .people
            .iter()
            .map(|person| (person.name.as_str(), person.you))
            .collect();
        assert_eq!(names, [("sam", true), ("ana", false)]);
    }

    #[test]
    fn top_right_dialect_flips_between_strudel_and_rustel_and_keeps_register_as_strudel() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());

        // 1. Pure web-Strudel score shows `· strudel`.
        replace_current_source(&mut app, r#"$: note("c3 e3 g3").s("sawtooth").lpf(1200)"#);
        assert!(!app.current_scene_uses_rustel_dialect());
        let mut terminal = Terminal::new(TestBackend::new(120, 24)).expect("test terminal");
        let started = Instant::now();
        terminal
            .draw(|frame| app.paint_into(frame, started).expect("paint frame"))
            .expect("draw frame");
        let text = buffer_text(terminal.backend().buffer());
        assert!(
            text.contains("· strudel"),
            "expected `· strudel` in header:\n{text}"
        );

        // 2. Score using `register(...)` and calling its custom helper STILL shows `· strudel`.
        replace_current_source(
            &mut app,
            "register('warm', (x, pat) => pat.lpf(x))\n$: note(\"c3\").s(\"sawtooth\").warm(800)",
        );
        assert!(!app.current_scene_uses_rustel_dialect());

        // 3. Score calling a Rustel-only feature (`loadCSound` / `vsti` / `limit`) flips to `· rustel`.
        replace_current_source(&mut app, r#"$: note("c3 e3").vsti("Surge XT")"#);
        assert!(app.current_scene_uses_rustel_dialect());
        terminal
            .draw(|frame| app.paint_into(frame, started).expect("paint frame"))
            .expect("draw frame");
        let text = buffer_text(terminal.backend().buffer());
        assert!(
            text.contains("· rustel"),
            "expected `· rustel` in header:\n{text}"
        );
    }

    #[test]
    fn web_strudel_compat_refuses_rustel_only_scores_and_allows_pure_strudel() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        app.toggle_web_strudel_compat();
        assert!(app.is_current_web_strudel_compat());

        let pure = std::sync::Arc::<str>::from(
            "register('myGain', (g, pat) => pat.gain(g))\n$: s(\"bd sd\").myGain(0.5)",
        );
        let rev = app.scenes.current().editor.revision();
        assert!(
            !app.refuse_unclean(rev, &pure),
            "pure web-Strudel with register() should not be refused"
        );

        let rustel_only = std::sync::Arc::<str>::from(r#"loadCSound("instr 1\nendin")"#);
        assert!(
            app.refuse_unclean(rev, &rustel_only),
            "Rustel-only loadCSound must be refused in Web-Strudel compat mode"
        );
        assert!(
            app.status.contains("Rustel-only"),
            "refusal status should explain Rustel-only incompatibility: {}",
            app.status
        );
    }

    #[test]
    fn reference_and_autocomplete_dim_and_strikethrough_rustel_only_entries_in_compat_mode() {
        let reference = Reference::load(|_| true);
        let theme = Theme::built_in_default();
        let area = Rect::new(0, 0, 72, 20);

        // 1. In Web-Strudel compat mode: `loadCSound` is dimmed + crossed out with `[Rustel only]`.
        let mut compat_panel = ReferencePanel::browse_for(&reference, "loadCSound");
        compat_panel.web_strudel_compat = true;
        compat_panel.refresh(&reference);

        let mut compat_buf = Buffer::empty(area);
        ReferenceView::test_default(&reference, &compat_panel, &theme)
            .render(area, &mut compat_buf);
        let text = buffer_text(&compat_buf);
        assert!(
            text.contains("[Rustel only]"),
            "expected [Rustel only] tag in compat reference view:\n{text}"
        );

        // Locate the list row drawing `loadCSound` (skipping the `search:` row) and assert DIM + CROSSED_OUT.
        let mut found_crossed_out = false;
        for y in 3..area.height {
            let row: String = (0..area.width)
                .map(|x| compat_buf.cell((x, y)).expect("cell").symbol())
                .collect();
            if let Some(col) = row.find("loadCSound") {
                let cell = compat_buf.cell((col as u16, y)).expect("name cell");
                assert!(
                    cell.modifier.contains(Modifier::CROSSED_OUT),
                    "loadCSound should be CROSSED_OUT in compat mode"
                );
                assert!(
                    cell.modifier.contains(Modifier::DIM),
                    "loadCSound should be DIM in compat mode"
                );
                assert_eq!(cell.fg, theme.muted);
                found_crossed_out = true;
                break;
            }
        }
        assert!(found_crossed_out, "did not find loadCSound row in:\n{text}");

        // 2. Standard web-Strudel entries (`lpf`) are NOT crossed out in compat mode,
        //    and rank ahead of Rustel-only entries (like `limit`) when querying `"l"`.
        let mut sorted_panel = ReferencePanel::browse_for(&reference, "l");
        sorted_panel.web_strudel_compat = true;
        sorted_panel.refresh(&reference);
        let first_rustel = sorted_panel
            .results
            .iter()
            .position(|&idx| reference.entry(idx).is_some_and(|e| e.is_rustel_only()));
        let last_compat_before_extended = sorted_panel
            .results
            .iter()
            .take(first_rustel.unwrap_or(sorted_panel.results.len()))
            .all(|&idx| reference.entry(idx).is_some_and(|e| !e.is_rustel_only()));
        assert!(
            last_compat_before_extended,
            "web-Strudel entries must rank ahead of Rustel-only entries"
        );

        // 3. In normal Rustel mode (`web_strudel_compat == false`), `loadCSound` is NOT crossed out.
        let normal_panel = ReferencePanel::browse_for(&reference, "loadCSound");
        let mut normal_buf = Buffer::empty(area);
        ReferenceView::test_default(&reference, &normal_panel, &theme)
            .render(area, &mut normal_buf);
        let normal_text = buffer_text(&normal_buf);
        assert!(
            !normal_text.contains("[Rustel only]"),
            "normal Rustel mode should not show [Rustel only]:\n{normal_text}"
        );
        for y in 3..area.height {
            let row: String = (0..area.width)
                .map(|x| normal_buf.cell((x, y)).expect("cell").symbol())
                .collect();
            if let Some(col) = row.find("loadCSound") {
                let cell = normal_buf.cell((col as u16, y)).expect("name cell");
                assert!(
                    !cell.modifier.contains(Modifier::CROSSED_OUT),
                    "loadCSound must not be crossed out in normal Rustel mode"
                );
                break;
            }
        }
    }
}
