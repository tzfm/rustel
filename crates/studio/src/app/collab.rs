//! Shared sessions in Studio: the collab view, the Collab panel, and
//! per-server subsets (`strudel` vs `rustel`).
//!
//! Hosting or joining a session makes a set of its own, named after the
//! server and the day, with one scene for each pane of the session. While
//! the session is attached, that set is the collab view: each pane's text,
//! caret and evaluations go to the others and theirs come back, each
//! pane's undo is the session's, and what a set of your own does with
//! files and other sets is locked ([`LocalOnly`]). Leaving keeps the set
//! as an ordinary set of your own.
//!
//! ```text
//! Host / Join --> Joining (the set from before on screen)
//!                    |  first pane arrives: its set opens
//!                    v
//!                  InSet (pane N = scene "pane N") --> Leave: a set of your own
//! ```

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

use ratatui::style::Color;
use rustel_transpiler::Language;

use super::*;
use crate::collab::{
    ByteEdit, CollabDialect, CollabEvent, CollabProtocol, CollabStatus, LocalOnly,
    SceneCapabilities, Session,
};
use crate::collab_panel::{
    ActivityEntry, CollabAction, CollabPanel, CollabPanelData, CollabPerson, MAX_ACTIVITY_ENTRIES,
    action_at, close_at, current_hhmm, link_at, max_activity_scroll,
};
use crate::editor::{ByteOffset, Edit, EditOrigin, Revision, SharedStep, Transaction};
use crate::prefs::{
    CollabServerPref, DEFAULT_COLLAB_SERVER_NAME, DEFAULT_COLLAB_SERVER_URL, default_collab_server,
};
use crate::view::{CollabChip, PeerMark};

/// Why an evaluation is being installed: one someone else sent.
pub(super) const FROM_THE_ROOM: &str = "session";

/// How long an evaluation from the session waits for its text to arrive.
/// The text and the evaluation can travel apart, so the evaluation can
/// come first. One whose text never arrives does not play.
const TEXT_WAIT: Duration = Duration::from_secs(1);

/// The shortest time between two evaluations of one pane from the session
/// that play here. One that comes sooner waits, and a newer one takes its
/// place.
const PLAY_GAP: Duration = Duration::from_millis(250);

/// The largest evaluation from the session that plays here, in bytes. A
/// score is far smaller.
const MAX_HEARD_BYTES: usize = 256 * 1024;

/// What a panic in the web editor sends: it stops the sound, and it is the
/// one evaluation that plays with no text of its own in the session.
const PANIC: &str = "silence";

/// The longest name the others see on a caret.
const MAX_NAME_CHARS: usize = 32;

/// Whether a server picker hosts a new session or joins an existing one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CollabPickIntent {
    Host,
    Join,
}

/// The shared session this Studio is in, with the set that holds its panes.
pub(super) struct CollabView {
    session: Box<dyn Session>,
    protocol: &'static dyn CollabProtocol,
    /// The server as the panels name it.
    server: String,
    /// Which language subset this session enforces (`strudel` vs `rustel`).
    dialect: CollabDialect,
    /// Hard dialect ceiling from the server entry this session joined through.
    max_dialect: CollabDialect,
    stage: Stage,
    /// The Collab panel, while it is open.
    panel: Option<CollabPanel>,
    /// Joins, leaves and evaluations, for the Collab panel. Bounded.
    activity: VecDeque<ActivityEntry>,
    /// Last-seen peers by client id, to tell joins, leaves and renames apart.
    known_peers: HashMap<u64, (String, Color)>,
    /// Whether the session has reached `Connected` once.
    was_connected: bool,
    /// Whether the session is reconnecting now, so the feed says it once.
    in_reconnecting: bool,
    /// The pane a link named, selected once the document has arrived.
    focus: Option<String>,
    /// This Studio asked for a pane: the next one to arrive is selected.
    adding: bool,
    /// The caret the session was last told: its scene and editor bytes.
    caret: Option<(SceneId, usize, usize)>,
    /// The session's panes, in the order the session lists them.
    panes: Vec<PaneScene>,
}

/// Where a session stands on screen.
enum Stage {
    /// The set from before stays on screen until the first pane arrives.
    /// That pane starts a set named `folder` under the sets folder. A host
    /// copies the session's link then.
    Joining { folder: String, hosting: bool },
    /// The session's set is the one on screen.
    InSet,
}

/// One pane of the session and the scene that holds its text.
struct PaneScene {
    pane: String,
    scene: SceneId,
    /// The protocol's name for what the pane holds.
    kind: String,
    /// What Studio plays it in; `None` for a kind Studio does not play.
    language: Option<Language>,
    /// The editor revision the session has, so only new text is sent.
    pushed: Option<Revision>,
    /// An evaluation from the session, waiting for its text.
    heard: Option<Heard>,
    /// When an evaluation from the session last played here.
    played: Option<Instant>,
    /// Whether anyone evaluated the pane, here or in the session.
    evaluated: bool,
}

/// An evaluation someone sent: who, what, and when it arrived.
struct Heard {
    user: String,
    body: String,
    at: Instant,
    /// Editor revision last checked when waiting for text to arrive, avoiding
    /// repeated full-source scans on unchanged frames.
    checked: Option<Revision>,
}

impl CollabView {
    fn new(
        session: Box<dyn Session>,
        protocol: &'static dyn CollabProtocol,
        server: String,
        dialect: CollabDialect,
        stage: Stage,
    ) -> Self {
        let known_peers = session
            .peers()
            .iter()
            .filter(|peer| !peer.name.trim().is_empty())
            .map(|peer| {
                let colour = hex_colour(&peer.colour).unwrap_or(Color::Cyan);
                (peer.client, (peer.name.clone(), colour))
            })
            .collect();
        let was_connected = *session.status() == CollabStatus::Connected;
        let in_reconnecting = matches!(session.status(), CollabStatus::Reconnecting(_));
        let mut view = Self {
            session,
            protocol,
            server,
            dialect,
            max_dialect: dialect,
            stage,
            panel: Some(CollabPanel::default()),
            activity: VecDeque::new(),
            known_peers,
            was_connected,
            in_reconnecting,
            focus: None,
            adding: false,
            caret: None,
            panes: Vec::new(),
        };
        if was_connected {
            let text = format!("connected to {}", view.server);
            view.note(None, "●", text);
        }
        view
    }

    /// Whether the session's set is the one on screen.
    fn in_set(&self) -> bool {
        matches!(self.stage, Stage::InSet)
    }

    fn pane_of(&self, scene: SceneId) -> Option<&PaneScene> {
        self.panes.iter().find(|pane| pane.scene == scene)
    }

    fn index_of(&self, pane: &str) -> Option<usize> {
        self.panes.iter().position(|entry| entry.pane == pane)
    }

    fn note(&mut self, colour: Option<Color>, icon: &'static str, text: String) {
        if self.activity.len() >= MAX_ACTIVITY_ENTRIES {
            self.activity.pop_front();
        }
        self.activity.push_back(ActivityEntry {
            stamp: current_hhmm(),
            icon,
            colour,
            text,
        });
    }

    fn peer_colour(&self, user: &str) -> Option<Color> {
        let (me, my_colour) = self.session.me();
        if me == user {
            return hex_colour(my_colour);
        }
        self.session
            .peers()
            .iter()
            .find(|peer| peer.name == user)
            .and_then(|peer| hex_colour(&peer.colour))
            .or_else(|| {
                self.known_peers
                    .values()
                    .find(|(name, _)| name == user)
                    .map(|(_, colour)| *colour)
            })
    }

    /// Diff the session's peers against `known_peers` and log every join,
    /// leave, and rename in client order.
    fn sync_peer_activity(&mut self) {
        let current_peers: Vec<(u64, String, Color)> = self
            .session
            .peers()
            .iter()
            .filter(|peer| !peer.name.trim().is_empty())
            .map(|peer| {
                (
                    peer.client,
                    peer.name.clone(),
                    hex_colour(&peer.colour).unwrap_or(Color::Cyan),
                )
            })
            .collect();
        let current_ids: HashSet<u64> = current_peers.iter().map(|(id, _, _)| *id).collect();
        let mut left: Vec<(u64, String, Color)> = self
            .known_peers
            .iter()
            .filter(|(client, _)| !current_ids.contains(client))
            .map(|(&client, (name, colour))| (client, name.clone(), *colour))
            .collect();
        left.sort_by_key(|(client, _, _)| *client);
        for (client, name, colour) in left {
            self.known_peers.remove(&client);
            self.note(Some(colour), "○", format!("{name} left"));
        }
        let mut sorted = current_peers;
        sorted.sort_by_key(|(client, _, _)| *client);
        for (client, name, colour) in sorted {
            match self.known_peers.insert(client, (name.clone(), colour)) {
                None => self.note(Some(colour), "●", format!("{name} joined")),
                Some((old_name, _)) if old_name != name => {
                    self.note(Some(colour), "·", format!("{old_name} is now {name}"));
                }
                Some(_) => {}
            }
        }
    }
}

/// The folder a session's set is made in: the server's name and the day,
/// as `flok-collab-2026-12-10`.
fn collab_set_folder(server: &str, day: &str) -> String {
    let slug: String = server
        .trim()
        .chars()
        .filter_map(|character| match character {
            'a'..='z' | '0'..='9' | '-' => Some(character),
            'A'..='Z' => Some(character.to_ascii_lowercase()),
            ' ' => Some('-'),
            _ => None,
        })
        .collect();
    let slug = slug.trim_matches('-');
    let slug = if slug.is_empty() { "shared" } else { slug };
    format!("{slug}-collab-{day}")
}

/// What the name prompt joins once a name is confirmed.
#[derive(Clone, Debug)]
pub(super) enum PendingSession {
    /// A room name or link someone gave.
    Join {
        server: CollabServerPref,
        room: String,
    },
    /// A new room this Studio starts, in the language of the scene it was
    /// started from.
    New {
        server: CollabServerPref,
        room: String,
        language: Language,
    },
}

/// In-progress Settings > Collab add-server wizard state.
#[derive(Clone, Debug)]
pub(super) struct PendingCollabServerDraft {
    pub protocol: String,
    pub name: Option<String>,
    pub server: Option<String>,
}

/// Validate a collaboration server display name for Settings > Collab.
pub(super) fn validate_collab_server_name(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(format!(
            "type a server name (e.g. {DEFAULT_COLLAB_SERVER_NAME}, Studio)"
        ));
    }
    if name.chars().count() > MAX_NAME_CHARS || name.chars().any(char::is_control) {
        return Err(format!(
            "a server name is at most {MAX_NAME_CHARS} characters, on one line"
        ));
    }
    Ok(name.to_owned())
}

/// Validate a collaboration server URL for Settings > Collab.
pub(super) fn validate_collab_server_url(raw: &str) -> Result<String, String> {
    let text = raw.trim().trim_end_matches('/');
    if text.is_empty() {
        return Err(format!(
            "type a server address (e.g. {DEFAULT_COLLAB_SERVER_URL})"
        ));
    }
    if text.chars().any(char::is_whitespace) {
        return Err("a server address cannot contain spaces".into());
    }
    let Some((scheme, rest)) = text.split_once("://") else {
        return Err("a server address starts with wss://, ws://, https:// or http://".into());
    };
    if !matches!(
        scheme.to_ascii_lowercase().as_str(),
        "wss" | "ws" | "https" | "http"
    ) || rest.is_empty()
    {
        return Err("a server address starts with wss://, ws://, https:// or http://".into());
    }
    Ok(text.to_owned())
}

impl App {
    /// Whether at least one collaboration server is configured.
    pub(super) fn has_collab_servers(&self) -> bool {
        !self.prefs.collab_servers().is_empty()
    }

    /// When exactly one collaboration server is configured, borrow its display
    /// name for the Scene menu heading (`Collab (<name>)`).
    pub(super) fn single_collab_server_name(&self) -> Option<&str> {
        self.prefs.single_collab_server_name()
    }

    /// Snapshot for the Settings > Collaboration tab.
    pub(super) fn collab_settings_page(&self) -> crate::settings::CollabPage {
        let servers = self
            .prefs
            .collab_servers()
            .into_iter()
            .map(|entry| crate::settings::CollabServerRow {
                name: entry.display_name().to_owned(),
                protocol: crate::collab::protocol(&entry.protocol).name().to_owned(),
                server: entry.server,
                dialect: entry.dialect,
            })
            .collect();
        crate::settings::CollabPage {
            display_name: self.prefs.collab_name.clone(),
            servers,
        }
    }

    /// Save a new display name from Settings > Collaboration.
    pub(super) fn set_collab_display_name(&mut self, raw: &str) -> Result<(), String> {
        let name = raw.trim();
        if name.is_empty() {
            self.clear_collab_display_name();
            return Ok(());
        }
        if name.chars().count() > MAX_NAME_CHARS || name.chars().any(char::is_control) {
            return Err(format!(
                "a name is at most {MAX_NAME_CHARS} characters, on one line"
            ));
        }
        self.prefs.collab_name = Some(name.to_owned());
        self.save_prefs_soon();
        self.status = format!("collaboration display name: {name}");
        self.dirty_frame = true;
        Ok(())
    }

    /// Clear the saved collaboration display name.
    pub(super) fn clear_collab_display_name(&mut self) {
        if self.prefs.collab_name.take().is_some() {
            self.save_prefs_soon();
            self.status = "collaboration display name cleared".into();
        } else {
            self.status = "collaboration display name is not set".into();
        }
        self.dirty_frame = true;
    }

    /// Begin adding a server entry from Settings > Collab.
    /// Auto-selects the sole protocol when only one is built in; opens a
    /// protocol picker when multiple protocols exist.
    pub(super) fn start_add_collab_server(&mut self) {
        let protocols = crate::collab::PROTOCOLS;
        if protocols.len() <= 1 {
            let protocol = protocols[0];
            self.pending_collab_draft = Some(PendingCollabServerDraft {
                protocol: protocol.id().to_owned(),
                name: None,
                server: None,
            });
            self.open_set_prompt(SetPrompt::AddCollabServerName);
        } else {
            self.open_set_prompt(SetPrompt::PickCollabProtocol);
        }
    }

    /// Continue adding a server after choosing a protocol from `PickCollabProtocol`.
    pub(super) fn choose_collab_protocol_for_add(&mut self, protocol_id: &str) {
        let protocol = crate::collab::protocol(protocol_id);
        self.pending_collab_draft = Some(PendingCollabServerDraft {
            protocol: protocol.id().to_owned(),
            name: None,
            server: None,
        });
        self.open_set_prompt(SetPrompt::AddCollabServerName);
    }

    /// Step 2 of add wizard: validate the server name and move to the URL step.
    pub(super) fn submit_add_collab_server_name(&mut self, raw: &str) -> Result<(), String> {
        let name = validate_collab_server_name(raw)?;
        if self.prefs.collab_server_name_taken(&name, None) {
            return Err(format!("a server named \"{name}\" already exists"));
        }
        let draft = self
            .pending_collab_draft
            .get_or_insert_with(|| PendingCollabServerDraft {
                protocol: crate::collab::PROTOCOLS[0].id().to_owned(),
                name: None,
                server: None,
            });
        draft.name = Some(name);
        self.open_set_prompt(SetPrompt::AddCollabServerUrl);
        Ok(())
    }

    /// Step 3 of add wizard: validate the URL and move to the subset picker.
    pub(super) fn submit_add_collab_server_url(&mut self, raw: &str) -> Result<(), String> {
        let server = validate_collab_server_url(raw)?;
        let protocol_id = self
            .pending_collab_draft
            .as_ref()
            .map(|draft| draft.protocol.as_str())
            .unwrap_or_else(|| crate::collab::PROTOCOLS[0].id());
        if self
            .prefs
            .collab_server_url_taken(protocol_id, &server, None)
        {
            return Err("a server with this URL already exists".into());
        }
        let draft = self
            .pending_collab_draft
            .get_or_insert_with(|| PendingCollabServerDraft {
                protocol: crate::collab::PROTOCOLS[0].id().to_owned(),
                name: None,
                server: None,
            });
        draft.server = Some(server);
        self.open_set_prompt(SetPrompt::AddCollabServerDialect);
        Ok(())
    }

    /// Step 4 of add wizard: finalize the new server with the chosen subset.
    pub(super) fn finish_add_collab_server_dialect(
        &mut self,
        dialect: CollabDialect,
    ) -> Result<(), String> {
        let Some(draft) = self.pending_collab_draft.take() else {
            return Err("no pending server to add".into());
        };
        let protocol = crate::collab::protocol(&draft.protocol);
        let name = draft
            .name
            .unwrap_or_else(|| DEFAULT_COLLAB_SERVER_NAME.to_owned());
        let server = draft
            .server
            .unwrap_or_else(|| DEFAULT_COLLAB_SERVER_URL.to_owned());
        self.add_collab_server_entry(&name, protocol.id(), &server, dialect)
    }

    /// Validate and append a new collaboration server entry.
    pub(super) fn add_collab_server_entry(
        &mut self,
        raw_name: &str,
        protocol_id: &str,
        raw_url: &str,
        dialect: CollabDialect,
    ) -> Result<(), String> {
        let name = validate_collab_server_name(raw_name)?;
        let server = validate_collab_server_url(raw_url)?;
        let protocol = crate::collab::protocol(protocol_id);
        if self.prefs.collab_server_name_taken(&name, None) {
            return Err(format!("a server named \"{name}\" already exists"));
        }
        if self
            .prefs
            .collab_server_url_taken(protocol.id(), &server, None)
        {
            return Err("a server with this URL already exists".into());
        }
        self.prefs.add_collab_server(CollabServerPref {
            name: name.clone(),
            protocol: protocol.id().to_owned(),
            server: server.clone(),
            dialect,
        });
        self.save_prefs_soon();
        self.status = format!("added {name} ({server}, {})", dialect.label());
        self.dirty_frame = true;
        Ok(())
    }

    /// Finish renaming server entry `index`.
    pub(super) fn finish_rename_collab_server(
        &mut self,
        index: usize,
        raw: &str,
    ) -> Result<(), String> {
        let name = validate_collab_server_name(raw)?;
        if self.prefs.collab_server_name_taken(&name, Some(index)) {
            return Err(format!("a server named \"{name}\" already exists"));
        }
        if self.prefs.rename_collab_server(index, name.clone()) {
            self.save_prefs_soon();
            self.status = format!("renamed collaboration server to {name}");
            self.dirty_frame = true;
        }
        Ok(())
    }

    /// Finish editing server entry `index`'s URL.
    pub(super) fn finish_edit_collab_server(
        &mut self,
        index: usize,
        raw: &str,
    ) -> Result<(), String> {
        let server = validate_collab_server_url(raw)?;
        let protocol = self
            .prefs
            .collab_servers()
            .get(index)
            .map(|entry| entry.protocol.clone())
            .unwrap_or_else(|| crate::collab::PROTOCOLS[0].id().to_owned());
        if self
            .prefs
            .collab_server_url_taken(&protocol, &server, Some(index))
        {
            return Err("a server with this URL already exists".into());
        }
        if self.prefs.edit_collab_server(index, server.clone()) {
            self.save_prefs_soon();
            self.status = format!("updated collaboration server to {server}");
            self.dirty_frame = true;
        }
        Ok(())
    }

    /// Toggle server `index`'s subset (`strudel` <-> `rustel`).
    pub(super) fn toggle_collab_server_dialect(&mut self, index: usize) {
        if let Some(dialect) = self.prefs.toggle_collab_server_dialect(index) {
            self.save_prefs_soon();
            self.status = format!("server subset: {}", dialect.label());
            self.dirty_frame = true;
        }
    }

    /// Remove server `index` from Settings > Collaboration (down to 0 entries).
    pub(super) fn remove_collab_server(&mut self, index: usize) {
        if let Some(gone) = self.prefs.remove_collab_server(index) {
            self.save_prefs_soon();
            self.status = format!("removed {} ({})", gone.server, gone.dialect.label());
            self.dirty_frame = true;
        }
    }

    /// Restore the built-in default collaboration servers.
    pub(super) fn reset_collab_servers(&mut self) {
        self.prefs.reset_collab_servers();
        self.save_prefs_soon();
        self.status =
            format!("collaboration servers reset to defaults ({DEFAULT_COLLAB_SERVER_NAME})");
        self.dirty_frame = true;
    }

    /// Capability policy for `scene`: a scene of a shared session's set
    /// follows the session's latched subset, and any other scene is your own.
    pub(super) fn scene_capabilities(&self, scene: SceneId) -> SceneCapabilities {
        match &self.collab {
            Some(view) if view.in_set() && self.scenes.get(scene).is_some() => {
                SceneCapabilities::for_room(view.dialect)
            }
            _ => SceneCapabilities::FULL,
        }
    }

    /// The Flok target of a pane and whether Studio can play it.
    pub(super) fn collab_target(&self, scene: SceneId) -> Option<(&str, bool)> {
        let pane = self.collab.as_ref()?.pane_of(scene)?;
        Some((&pane.kind, pane.language.is_some()))
    }

    pub(super) fn unsupported_collab_target(&self, scene: SceneId) -> Option<&str> {
        self.collab_target(scene)
            .and_then(|(kind, playable)| (!playable).then_some(kind))
    }

    pub(super) fn refuse_unsupported_target(&mut self) -> bool {
        let Some(kind) = self.unsupported_collab_target(self.scenes.current().id) else {
            return false;
        };
        self.status = format!("{} is edit and sync only", view::collab_kind_label(kind));
        self.dirty_frame = true;
        true
    }

    /// Centralized capability policy for the active scene.
    pub(super) fn current_scene_capabilities(&self) -> SceneCapabilities {
        self.scene_capabilities(self.scenes.current().id)
    }

    /// Whether the set on screen is a shared session's.
    pub(super) fn in_collab_view(&self) -> bool {
        self.collab.as_ref().is_some_and(CollabView::in_set)
    }

    /// Refuse `action` with its one line while the set on screen is a
    /// shared session's. Returns whether it refused.
    pub(super) fn refuse_local_only(&mut self, action: LocalOnly) -> bool {
        match self.current_scene_capabilities().allows(action) {
            Ok(()) => false,
            Err(reason) => {
                self.status = reason.into();
                self.dirty_frame = true;
                true
            }
        }
    }

    /// Whether the active scene is enforcing Web-Strudel compatibility.
    pub(super) fn is_current_web_strudel_compat(&self) -> bool {
        self.current_scene_capabilities().web_strudel_subset
    }

    /// Whether `scene` is enforcing Web-Strudel compatibility.
    pub(super) fn scene_is_web_strudel_compat(&self, scene: &super::super::scenes::Scene) -> bool {
        self.scene_capabilities(scene.id).web_strudel_subset
    }

    /// Whose text an evaluation of `scene` runs, a snippet previewed over
    /// its score included: the composite carries the scene's text.
    pub(super) fn origin_for(&self, scene: SceneId) -> rustel_runtime::ScoreOrigin {
        self.scene_capabilities(scene).origin
    }

    /// The part of the session's stack a scene plays as: each pane Studio
    /// plays is one part, so its update replaces only its own. `None` for
    /// a scene outside a session, which plays as a whole score.
    pub(super) fn part_for(&self, scene: SceneId) -> Option<rustel_runtime::PartId> {
        let pane = self.collab.as_ref()?.pane_of(scene)?;
        pane.language?;
        Some(rustel_runtime::PartId(scene.0))
    }

    /// Whether a session is attached or on its way, which Leave and the
    /// Collab panel answer to.
    pub(super) fn in_collab_session(&self) -> bool {
        self.collab.is_some()
    }

    /// Whether the Collab panel is visible right now: outside zen, while a
    /// session is attached and its panel is open.
    pub(super) fn collab_panel_visible(&self) -> bool {
        !self.ui_settings.zen
            && self
                .collab
                .as_ref()
                .is_some_and(|view| view.panel.is_some())
    }

    /// Hide the Collab panel, returning whether it was open.
    pub(super) fn hide_collab_panel(&mut self) -> bool {
        self.collab
            .as_mut()
            .is_some_and(|view| view.panel.take().is_some())
    }

    /// Snapshot of the session for rendering and hit-testing.
    pub(super) fn collab_panel_data(&self) -> Option<CollabPanelData<'_>> {
        let view = self.collab.as_ref()?;
        Some(self.collab_panel_data_for(view))
    }

    /// Borrow both the open panel state and its snapshot for rendering.
    pub(super) fn collab_panel_view_pair(&self) -> Option<(&CollabPanel, CollabPanelData<'_>)> {
        let view = self.collab.as_ref()?;
        let panel = view.panel.as_ref()?;
        Some((panel, self.collab_panel_data_for(view)))
    }

    fn collab_panel_data_for<'a>(&self, view: &'a CollabView) -> CollabPanelData<'a> {
        let session = &view.session;
        let (my_name, my_colour) = session.me();
        let mut people = vec![CollabPerson {
            name: my_name.to_owned(),
            colour: hex_colour(my_colour).unwrap_or(Color::Cyan),
            you: true,
            pane: view
                .pane_of(self.scenes.current().id)
                .map(|pane| pane.pane.clone()),
        }];
        people.extend(session.peers().iter().map(|peer| CollabPerson {
            name: peer.name.clone(),
            colour: hex_colour(&peer.colour).unwrap_or(Color::Cyan),
            you: false,
            pane: peer.pane.clone(),
        }));
        CollabPanelData {
            server: &view.server,
            status: session.status(),
            link: session.link(),
            dialect: view.dialect,
            details: session.details(),
            people,
            activity: &view.activity,
        }
    }

    /// Toggle the Collab panel while a session is attached.
    pub(super) fn toggle_collab_panel(&mut self) {
        let Some(is_open) = self.collab.as_ref().map(|view| view.panel.is_some()) else {
            self.say_not_in_session();
            return;
        };
        if is_open {
            self.close_panel(PanelKind::Collab);
            return;
        }
        if self.ui_settings.zen {
            self.status = "collab panel: leave zen for the docked collab panel".into();
            self.dirty_frame = true;
            return;
        }
        if let Some(view) = self.collab.as_mut() {
            view.panel = Some(CollabPanel::default());
        }
        self.invalidate_maps();
        self.focus_panel(PanelKind::Collab);
        self.status = "collab panel opened · ↑/↓ action · Enter runs · Esc closes".into();
        self.dirty_frame = true;
    }

    fn collab_panel_mut(&mut self) -> Option<&mut CollabPanel> {
        self.collab.as_mut()?.panel.as_mut()
    }

    /// Run one quick action from the Collab panel.
    fn run_collab_action(&mut self, action: CollabAction) {
        match action {
            CollabAction::CopyLink => self.copy_session_link(),
            CollabAction::CopySessionName => self.copy_collab_session_name(),
            CollabAction::LeaveSession => self.request_leave_collab_session(),
        }
    }

    /// Keyboard handler for the focused Collab panel.
    pub(super) fn handle_collab_panel_key(&mut self, code: KeyCode) -> bool {
        if !self.collab_panel_visible() || self.regions.collab.is_empty() {
            self.focus = Focus::Editor;
            return false;
        }
        let max_scroll = self
            .collab_panel_data()
            .map_or(0, |data| max_activity_scroll(self.regions.collab, &data));
        let Some(panel) = self.collab_panel_mut() else {
            return false;
        };
        match code {
            KeyCode::Up => panel.move_action(-1),
            KeyCode::Down => panel.move_action(1),
            KeyCode::Enter => {
                let action = panel.selected_action();
                self.run_collab_action(action);
                return true;
            }
            KeyCode::PageUp => panel.scroll_activity(5, max_scroll),
            KeyCode::PageDown => panel.scroll_activity(-5, max_scroll),
            KeyCode::Home => panel.jump_activity_top(max_scroll),
            KeyCode::End => panel.jump_activity_bottom(),
            KeyCode::Esc => {
                self.close_panel(PanelKind::Collab);
                return true;
            }
            _ => return false,
        }
        self.dirty_frame = true;
        true
    }

    /// Left-click handler for the docked Collab panel.
    pub(super) fn press_collab_panel(&mut self, x: u16, y: u16) -> bool {
        let area = self.regions.collab;
        if !self.collab_panel_visible() || !within(area, x, y) {
            return false;
        }
        let hit = self.collab_panel_data().map(|data| {
            (
                close_at(area, &data, x, y),
                link_at(area, &data, x, y),
                action_at(area, &data, x, y),
            )
        });
        let Some((closed, clicked_link, action)) = hit else {
            return false;
        };
        if closed {
            self.close_panel(PanelKind::Collab);
            self.pointer = Some(Pointer::Panel);
            return true;
        }
        self.focus_panel(PanelKind::Collab);
        self.pointer = Some(Pointer::Panel);
        if clicked_link {
            self.open_session_page();
        } else if let Some(action) = action {
            if let Some(panel) = self.collab_panel_mut() {
                panel.select_action(action);
            }
            self.run_collab_action(action);
        }
        self.dirty_frame = true;
        true
    }

    /// Mouse wheel handler over the Collab panel: scrolls the activity feed.
    pub(super) fn wheel_collab_panel(&mut self, x: u16, y: u16, direction: f32) -> bool {
        let area = self.regions.collab;
        if !self.collab_panel_visible() || !within(area, x, y) {
            return false;
        }
        let max_scroll = self
            .collab_panel_data()
            .map_or(0, |data| max_activity_scroll(area, &data));
        let Some(panel) = self.collab_panel_mut() else {
            return false;
        };
        // Positive direction is wheel up (older entries).
        panel.scroll_activity(if direction > 0.0 { 3 } else { -3 }, max_scroll);
        self.dirty_frame = true;
        true
    }

    /// Whether the active `.strudel` scene uses any Rustel-only feature
    /// (causing the top-right dialect pill to display `rustel` instead of `strudel`).
    pub(super) fn current_scene_uses_rustel_dialect(&self) -> bool {
        let scene = self.scenes.current();
        if !scene.is_score()
            || scene.language() != Language::Strudel
            || self.unsupported_collab_target(scene.id).is_some()
        {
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

    /// The scene strip's badge for a pane's scene: the people in that pane.
    pub(super) fn collab_chip_for(&self, id: SceneId) -> Option<CollabChip> {
        let view = self.collab.as_ref()?;
        let pane = view.pane_of(id)?;
        let here = usize::from(self.scenes.current().id == id);
        let others = view
            .session
            .peers()
            .iter()
            .filter(|peer| peer.pane.as_deref() == Some(pane.pane.as_str()))
            .count();
        Some(CollabChip {
            target: view::collab_kind_label(&pane.kind),
            people: others + here,
            connected: *view.session.status() == CollabStatus::Connected,
        })
    }

    /// The header's short tag for the session. Who is in it is the Collab
    /// panel's to list.
    pub(super) fn current_collab_header_label(&self) -> Option<String> {
        let view = self.collab.as_ref()?;
        let label = &view.server;
        Some(match view.session.status() {
            CollabStatus::Connecting => format!("{label} · connecting…"),
            CollabStatus::Connected => {
                let count = view.session.peers().len() + 1;
                let noun = if count == 1 { "person" } else { "people" };
                format!("{label} · {count} {noun}")
            }
            CollabStatus::Reconnecting(_) => format!("{label} · reconnecting…"),
        })
    }

    /// The carets in a pane's scene for the editor: this person's own name
    /// first, on the scene with the caret, so a moving peer never pushes
    /// the local badge sideways, then everyone else in that pane.
    pub(super) fn peer_marks_for(&self, scene: SceneId) -> Vec<PeerMark> {
        let Some((view, pane)) = self
            .collab
            .as_ref()
            .and_then(|view| Some((view, view.pane_of(scene)?)))
        else {
            return Vec::new();
        };
        let peers = view.session.peers();
        let mut marks = Vec::with_capacity(peers.len() + 1);
        if view.session.is_joined() && self.scenes.current().id == scene {
            let (name, colour) = view.session.me();
            let selection = self.scenes.current().editor.primary_selection();
            marks.push(PeerMark {
                name: name.to_owned(),
                colour: hex_colour(colour).unwrap_or(Color::Cyan),
                anchor: selection.anchor.0,
                head: selection.head.0,
                own: true,
            });
        }
        marks.extend(
            peers
                .iter()
                .filter(|peer| peer.pane.as_deref() == Some(pane.pane.as_str()))
                .filter_map(|peer| {
                    let (anchor, head) = peer.caret?;
                    Some(PeerMark {
                        name: peer.name.clone(),
                        colour: hex_colour(&peer.colour).unwrap_or(Color::Cyan),
                        anchor,
                        head,
                        own: false,
                    })
                }),
        );
        marks
    }

    /// The session of the score selected in the set panel, for its details.
    pub(super) fn set_panel_room(&self) -> Option<crate::set_panel::RoomDetails> {
        let id = self.set_panel.as_ref()?.selected_file()?.open?;
        let view = self.collab.as_ref()?;
        let pane = view.pane_of(id)?;
        let session = &view.session;
        let mut summary = vec![view.server.clone()];
        summary.push(match session.status() {
            CollabStatus::Connecting => "connecting…".to_owned(),
            CollabStatus::Connected => "connected".to_owned(),
            CollabStatus::Reconnecting(_) => "reconnecting…".to_owned(),
        });
        summary.push(view::collab_kind_label(&pane.kind));
        if pane.language.is_none() {
            summary.push("edit and sync only".into());
        }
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

    /// Synchronize the open reference column, and the suggestions it
    /// lists, with the active scene's capabilities: the subset, and in a
    /// shared session the `samples(...)` imports of Strudel panes, since a
    /// sound any pane loads is one everyone has.
    pub(super) fn sync_reference_compat(&mut self) {
        if self.reference_panel.is_none() {
            return;
        }
        if self
            .unsupported_collab_target(self.scenes.current().id)
            .is_some()
        {
            self.stop_preview();
            self.set_reference_panel(None);
            if self.focus == Focus::Panel(PanelKind::Reference) {
                self.focus = Focus::Editor;
            }
            self.invalidate_maps();
            self.dirty_frame = true;
            return;
        }
        let caps = self.current_scene_capabilities();
        let room_imports = caps.in_room.then(|| self.session_imports());
        let Some(panel) = self.reference_panel.as_mut() else {
            return;
        };
        let mut changed = false;
        if panel.web_strudel_compat != caps.web_strudel_subset {
            panel.set_web_strudel_compat(caps.web_strudel_subset);
            changed = true;
        }
        if panel.room_imports != room_imports {
            panel.set_room(room_imports);
            changed = true;
        }
        if changed {
            panel.refresh(&self.reference);
        }
    }

    /// The `samples(...)` imports of Strudel panes in the session.
    fn session_imports(&self) -> Vec<rustel_runtime::sounds::SamplesImport> {
        let Some(view) = self.collab.as_ref() else {
            return Vec::new();
        };
        view.panes
            .iter()
            .filter(|pane| pane.language == Some(Language::Strudel))
            .filter_map(|pane| self.scenes.get(pane.scene))
            .flat_map(|scene| rustel_runtime::sounds::samples_imports(&scene.editor.source()))
            .collect()
    }

    /// Start a session of one's own: picks the configured server (0 -> refused,
    /// 1 -> auto-selected, 2+ -> picker) and then asks for display name.
    pub(super) fn new_collab_session(&mut self) {
        if self.refuse_second_session() {
            return;
        }
        let servers = self.prefs.collab_servers();
        match servers.as_slice() {
            [] => {
                self.status =
                    "no collaboration servers configured - add one in Settings > Collaboration"
                        .into();
                self.dirty_frame = true;
            }
            [only] => self.host_collab_on_server(only.clone()),
            _ => self.open_set_prompt(SetPrompt::PickCollabServer(CollabPickIntent::Host)),
        }
    }

    /// Begin joining an existing session: picks the configured server (0 -> refused,
    /// 1 -> auto-selected, 2+ -> picker) and then asks for the room or URL.
    pub(super) fn start_join_collab_session(&mut self) {
        if self.refuse_second_session() {
            return;
        }
        let servers = self.prefs.collab_servers();
        match servers.as_slice() {
            [] => {
                self.status =
                    "no collaboration servers configured - add one in Settings > Collaboration"
                        .into();
                self.dirty_frame = true;
            }
            [only] => {
                self.pending_collab_server = Some(only.clone());
                self.open_set_prompt(SetPrompt::JoinCollab);
            }
            _ => self.open_set_prompt(SetPrompt::PickCollabServer(CollabPickIntent::Join)),
        }
    }

    /// One session at a time: another one is a new set, which means
    /// leaving this one first.
    fn refuse_second_session(&mut self) -> bool {
        if self.collab.is_none() {
            return false;
        }
        self.status = "leave the shared session first".into();
        self.dirty_frame = true;
        true
    }

    /// Handle a selection from `SetPrompt::PickCollabServer`.
    pub(super) fn choose_collab_server_for_session(
        &mut self,
        intent: CollabPickIntent,
        index: usize,
    ) {
        let servers = self.prefs.collab_servers();
        let Some(server) = servers.get(index).cloned() else {
            self.close_set_prompt();
            return;
        };
        match intent {
            CollabPickIntent::Host => self.host_collab_on_server(server),
            CollabPickIntent::Join => {
                self.pending_collab_server = Some(server);
                self.open_set_prompt(SetPrompt::JoinCollab);
            }
        }
    }

    /// A hosted session starts with one pane, in the language of the scene
    /// on screen when the session plays it, else in Strudel.
    fn host_collab_on_server(&mut self, server: CollabServerPref) {
        let protocol = crate::collab::protocol(&server.protocol);
        let current = self.scenes.current().language();
        let language = if protocol.plays(current).is_ok() {
            current
        } else {
            Language::Strudel
        };
        let room = protocol.new_room();
        self.pending_session = Some(PendingSession::New {
            server,
            room,
            language,
        });
        self.open_set_prompt(SetPrompt::CollabName);
    }

    /// The room is named from `--join` on the command line: allow falling back
    /// to the default server even if the saved server list is empty.
    pub(super) fn ask_collab_name_from_cli(&mut self, raw: &str) -> Result<(), String> {
        let server = self
            .prefs
            .collab_servers()
            .into_iter()
            .next()
            .unwrap_or_else(default_collab_server);
        self.pending_collab_server = Some(server);
        self.ask_collab_name(raw)
    }

    /// The room is named: ask who is joining. The name asked last time is
    /// offered, and Enter takes it.
    pub(super) fn ask_collab_name(&mut self, raw: &str) -> Result<(), String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err("type a session name or link".into());
        }
        let server = match self.pending_collab_server.clone() {
            Some(server) => server,
            None => self
                .prefs
                .collab_servers()
                .into_iter()
                .next()
                .ok_or_else(|| {
                    "no collaboration servers configured - add one in Settings > Collaboration"
                        .to_owned()
                })?,
        };
        // Checked here, where the room can still be retyped.
        crate::collab::protocol(&server.protocol).check(&server.server, raw)?;
        self.pending_session = Some(PendingSession::Join {
            server,
            room: raw.to_owned(),
        });
        self.pending_collab_server = None;
        self.open_set_prompt(SetPrompt::CollabName);
        Ok(())
    }

    /// The name is confirmed: remember it for next time and join.
    pub(super) fn join_collab_as(&mut self, name: &str) -> Result<(), String> {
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
            .take()
            .ok_or_else(|| "no session to join - pick Join again".to_owned())?;
        let (server, room, language) = match &pending {
            PendingSession::Join { server, room } => (server, room, None),
            PendingSession::New {
                server,
                room,
                language,
            } => (server, room, Some(*language)),
        };
        if let Err(reason) = self.join_collab(server, room, language, name.to_owned()) {
            // The prompt stays up with the reason, so it can be answered again.
            self.pending_session = Some(pending);
            return Err(reason);
        }
        if self.prefs.collab_name.as_deref() != Some(name) {
            self.prefs.collab_name = Some(name.to_owned());
            self.save_prefs_soon();
        }
        Ok(())
    }

    /// Join a room, by name or link, as `name` on `server`. A new room
    /// starts with one pane in `language`. The set from before stays on
    /// screen until the session's first pane arrives.
    fn join_collab(
        &mut self,
        server: &CollabServerPref,
        room: &str,
        language: Option<Language>,
        name: String,
    ) -> Result<(), String> {
        let protocol = crate::collab::protocol(&server.protocol);
        let start = language.map(|language| crate::collab::NewSession {
            language,
            subset: server.dialect,
        });
        let session =
            protocol.join_with_dialect(&server.server, room, start, server.dialect, name)?;
        self.attach_collab(session, protocol, server, language.is_some());
        Ok(())
    }

    /// What the server of a session is called here: the saved entry whose
    /// host the session's link names, else that host. A link can lead to a
    /// server other than the entry it was joined through.
    fn server_label(&self, link: &str, joined_through: &CollabServerPref) -> String {
        let host = |address: &str| {
            let url = url::Url::parse(address).ok()?;
            let host = url.host_str()?;
            Some(match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host.to_owned(),
            })
        };
        let Some(link_host) = host(link) else {
            return joined_through.display_name().to_owned();
        };
        if host(&joined_through.server).as_deref() == Some(link_host.as_str()) {
            return joined_through.display_name().to_owned();
        }
        self.prefs
            .collab_servers()
            .iter()
            .find(|entry| host(&entry.server).as_deref() == Some(link_host.as_str()))
            .map_or(link_host, |entry| entry.display_name().to_owned())
    }

    /// Take up `session`, joined through `server`, with the Collab panel
    /// open. Its set opens when its first pane arrives.
    fn attach_collab(
        &mut self,
        session: Box<dyn Session>,
        protocol: &'static dyn CollabProtocol,
        server: &CollabServerPref,
        hosting: bool,
    ) {
        let label = self.server_label(session.link(), server);
        let stage = Stage::Joining {
            folder: collab_set_folder(&label, &today()),
            hosting,
        };
        let view = CollabView::new(session, protocol, label, server.dialect, stage);
        self.log.push(
            LogLevel::Info,
            "session",
            format!("joining {} {}", view.server, view.session.link()),
        );
        self.status = format!("joining {}…", view.session.room());
        self.collab = Some(view);
        self.invalidate_maps();
        self.dirty_frame = true;
    }

    /// Leave the shared session early during quit so the awareness farewell
    /// frame can transmit while scenes and preferences flush.
    pub(super) fn disconnect_collab_for_quit(&mut self) {
        if let Some(view) = self.collab.take() {
            view.session.leave();
        }
    }

    /// Ask for confirmation before leaving the shared session.
    pub(super) fn request_leave_collab_session(&mut self) {
        if self.collab.is_none() {
            self.say_not_in_session();
            return;
        }
        self.open_set_prompt(SetPrompt::ConfirmLeaveCollab);
    }

    /// What the leave question says about the session.
    pub(super) fn collab_leave_note(&self) -> String {
        match &self.collab {
            Some(view) => format!(
                "disconnect from {} ({}) · others keep playing",
                view.server,
                view.session.room()
            ),
            None => "disconnect from this shared session?".into(),
        }
    }

    /// Leave the shared session. Its set stays open as a set of your own:
    /// its scores run as your own from now on, and nothing of it plays
    /// until you play it.
    pub(super) fn leave_collab_session(&mut self) {
        let Some(view) = self.collab.take() else {
            self.say_not_in_session();
            return;
        };
        let in_set = view.in_set();
        let CollabView {
            session,
            server,
            panes,
            ..
        } = view;
        let has_unsupported = panes.iter().any(|pane| pane.language.is_none());
        for pane in &panes {
            self.withdraw_deferred_update(pane.scene);
            if let Some(scene) = self.scenes.get_mut(pane.scene)
                && scene.editor.history_is_shared()
            {
                scene.editor.share_history(false);
            }
        }
        if self
            .pending_evaluation
            .as_ref()
            .is_some_and(|pending| panes.iter().any(|pane| pane.scene == pending.scene))
            && let Some(dropped) = self.pending_evaluation.take()
        {
            self.launch_arming.dropped_unsent(dropped.request_id);
            self.finish_evaluation_request(dropped.request_id, None);
        }
        let mut kept_parts = VecDeque::with_capacity(self.queued_part_evaluations.len());
        while let Some(pending) = self.queued_part_evaluations.pop_front() {
            if panes.iter().any(|pane| pane.scene == pending.scene) {
                self.launch_arming.dropped_unsent(pending.request_id);
                self.finish_evaluation_request(pending.request_id, None);
            } else {
                kept_parts.push_back(pending);
            }
        }
        self.queued_part_evaluations = kept_parts;
        self.pending_part_removals.clear();
        self.playing_parts.clear();
        if in_set
            || self
                .update_failure
                .is_some_and(|(scene, _)| panes.iter().any(|pane| pane.scene == scene))
        {
            self.update_failure = None;
            self.refused_update_owed = false;
            self.refused_update_awaits_look_ups = None;
        }
        self.log.push(
            LogLevel::Info,
            "session",
            format!("left {}", session.link()),
        );
        session.leave();
        if in_set && let Err(error) = self.handle_editor_effect(EditorEffect::Stop) {
            self.log.push(LogLevel::Warn, "session", error.to_string());
        }
        if self.focus == Focus::Panel(PanelKind::Collab) {
            self.focus = Focus::Editor;
        }
        self.sync_reference_compat();
        self.lint_pending = true;
        self.invalidate_maps();
        self.status = if in_set && has_unsupported {
            "left session · unsupported pane text now uses its local score language".into()
        } else if in_set {
            format!("left the {server} session · its set stays, as yours")
        } else {
            format!("left the {server} session")
        };
        self.dirty_frame = true;
    }

    /// Open the session on the web, to watch it or share it. Without a
    /// desktop the link goes to the clipboard.
    pub(super) fn open_session_page(&mut self) {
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

    /// Put the session link on the clipboard, to send it.
    pub(super) fn copy_session_link(&mut self) {
        let Some(link) = self.current_session_link() else {
            self.say_not_in_session();
            return;
        };
        let (status, toast) = match self.clipboard.set_text(link.clone()) {
            Ok(()) => (
                format!("copied {link} - send it to the others"),
                format!("copied {link}"),
            ),
            Err(error) => (
                format!("could not copy the link ({error}): {link}"),
                "could not copy link".into(),
            ),
        };
        self.status = status;
        self.toast(toast);
        self.dirty_frame = true;
    }

    /// Put the session's room name on the clipboard.
    pub(super) fn copy_collab_session_name(&mut self) {
        let Some(room) = self
            .collab
            .as_ref()
            .map(|view| view.session.room().to_owned())
        else {
            self.say_not_in_session();
            return;
        };
        let (status, toast) = match self.clipboard.set_text(room.clone()) {
            Ok(()) => (
                format!("copied session name: {room}"),
                format!("copied {room}"),
            ),
            Err(error) => (
                format!("could not copy session name ({error}): {room}"),
                "could not copy session name".into(),
            ),
        };
        self.status = status;
        self.toast(toast);
        self.dirty_frame = true;
    }

    fn current_session_link(&self) -> Option<String> {
        self.collab
            .as_ref()
            .map(|view| view.session.link().to_owned())
    }

    fn say_not_in_session(&mut self) {
        self.status = "not in a shared session".into();
        self.dirty_frame = true;
    }

    /// Send what this person did to the session, and apply what the others
    /// did. Called every frame. It never waits on the network.
    pub(super) fn pump_collab(&mut self) {
        if self.collab.is_none() {
            return;
        }
        self.send_local();
        let events = match self.collab.as_mut() {
            Some(view) => view.session.poll(),
            None => return,
        };
        let changed = !events.is_empty();
        // Panes that took the session's whole text, which holds every edit
        // of this batch.
        let mut whole = Vec::new();
        for event in events {
            self.take_collab_event(event, &mut whole);
        }
        self.settle_joined_panes();
        self.play_heard_evaluations();
        if changed {
            self.dirty_frame = true;
        }
    }

    /// This person's text, caret and undos in every pane, before anything
    /// remote lands: remote edits are placed in the text the session
    /// already has.
    fn send_local(&mut self) {
        let Some(view) = self.collab.as_mut() else {
            return;
        };
        let joined = view.session.is_joined();
        let current = self.scenes.current().id;
        let mut undone: Vec<(SceneId, Vec<ByteEdit>)> = Vec::new();
        for pane in &mut view.panes {
            let Some(scene) = self.scenes.get_mut(pane.scene) else {
                continue;
            };
            let steps = scene.editor.take_shared_steps();
            if !joined {
                continue;
            }
            let revision = scene.editor.revision();
            if pane.pushed != Some(revision) {
                view.session.push_text(&pane.pane, &scene.editor.source());
                pane.pushed = Some(revision);
            }
            if pane.scene == current {
                let selection = scene.editor.primary_selection();
                let caret = (pane.scene, selection.anchor.0, selection.head.0);
                if view.caret != Some(caret) {
                    view.caret = Some(caret);
                    view.session.push_caret(&pane.pane, caret.1, caret.2);
                }
            }
            let mut edits = Vec::new();
            for step in steps {
                let steps_back = match step {
                    SharedStep::Undo => view.session.undo(&pane.pane),
                    SharedStep::Redo => view.session.redo(&pane.pane),
                };
                edits.extend(steps_back.unwrap_or_default());
            }
            if !edits.is_empty() {
                undone.push((pane.scene, edits));
            }
        }
        for (scene, edits) in undone {
            self.apply_room_edits(scene, edits);
        }
    }

    fn take_collab_event(&mut self, event: CollabEvent, whole: &mut Vec<SceneId>) {
        let Some(view) = self.collab.as_mut() else {
            return;
        };
        match event {
            CollabEvent::Status(CollabStatus::Connected) => {
                self.log.push(
                    LogLevel::Info,
                    "session",
                    format!("connected to {}", view.session.link()),
                );
                let reconnected = view.in_reconnecting;
                view.in_reconnecting = false;
                if !view.was_connected {
                    view.was_connected = true;
                    let text = format!("connected to {}", view.server);
                    view.note(None, "●", text);
                } else if reconnected {
                    let text = format!("reconnected to {}", view.server);
                    view.note(None, "●", text);
                }
            }
            CollabEvent::Status(CollabStatus::Reconnecting(reason)) => {
                self.log.push(
                    LogLevel::Warn,
                    "session",
                    format!("lost {}: {reason} - reconnecting", view.session.link()),
                );
                if !view.in_reconnecting {
                    view.in_reconnecting = true;
                    view.note(None, "○", "reconnecting…".into());
                }
            }
            CollabEvent::Status(CollabStatus::Connecting) => {}
            CollabEvent::Peers => view.sync_peer_activity(),
            CollabEvent::Joined { focus } => {
                view.focus = focus;
                let (name, _) = view.session.me();
                let link = view.session.link().to_owned();
                let subset = view.session.subset();
                self.log.push(
                    LogLevel::Info,
                    "session",
                    format!("joined {link} as {name}"),
                );
                self.apply_room_subset(subset, true);
            }
            CollabEvent::Subset(subset) => self.apply_room_subset(subset, false),
            CollabEvent::Refused(reason) => {
                let link = view.session.link().to_owned();
                self.log
                    .push(LogLevel::Warn, "session", format!("left {link}: {reason}"));
                self.leave_collab_session();
                self.status = reason;
            }
            CollabEvent::PaneAdded {
                pane,
                kind,
                language,
                text,
            } => self.take_pane(pane, kind, language, &text),
            CollabEvent::PaneRetargeted {
                pane,
                kind,
                language,
            } => self.retarget_pane(&pane, kind, language),
            CollabEvent::PaneRemoved { pane } => self.drop_pane(&pane),
            CollabEvent::Edits { pane, edits } => {
                if let Some(scene) = view.index_of(&pane).map(|at| view.panes[at].scene)
                    && !whole.contains(&scene)
                    && !self.apply_room_edits(scene, edits)
                {
                    whole.push(scene);
                }
            }
            CollabEvent::Evaluated { pane, user, body } => {
                if body.len() > MAX_HEARD_BYTES {
                    self.log.push(
                        LogLevel::Warn,
                        "session",
                        format!("{user} evaluated more text than plays here - it did not play"),
                    );
                    return;
                }
                let Some(at) = view.index_of(&pane) else {
                    return;
                };
                let colour = view.peer_colour(&user);
                view.note(colour, "▶", format!("{user} ran pane {pane}"));
                let entry = &mut view.panes[at];
                if entry.language.is_some() {
                    entry.heard = Some(Heard {
                        user,
                        body,
                        at: Instant::now(),
                        checked: None,
                    });
                }
            }
        }
    }

    fn apply_room_subset(&mut self, subset: CollabDialect, initial: bool) {
        let Some(view) = self.collab.as_mut() else {
            return;
        };
        let subset = subset.clamp(view.max_dialect);
        if view.dialect == subset {
            return;
        }
        // Never let a remote document write widen a strict Strudel room into Rustel after join.
        if !initial
            && matches!(
                (view.dialect, subset),
                (CollabDialect::Strudel, CollabDialect::Rustel)
            )
        {
            return;
        }
        view.dialect = subset;
        if view.in_set() {
            self.sync_reference_compat();
            self.lint_pending = true;
            self.submit_lint();
        }
    }

    /// After the session's document arrived: the pane a link named takes
    /// the screen, and a session with no pane gets one.
    fn settle_joined_panes(&mut self) {
        let Some(view) = self.collab.as_mut() else {
            return;
        };
        if !view.session.is_joined() {
            return;
        }
        if let Some(focus) = view.focus.take()
            && let Some(at) = view.index_of(&focus)
        {
            let scene = view.panes[at].scene;
            if let Some(index) = self.scenes.index_of(scene) {
                self.select_scene(index);
            }
            return;
        }
        if view.panes.is_empty() && !view.in_set() && !view.adding {
            view.adding = true;
            if let Err(reason) = view.session.add_pane(Language::Strudel) {
                self.leave_collab_session();
                self.status = reason;
            }
        }
    }

    /// A pane arrived: the session's first opens its set, every later one
    /// is a new scene of it.
    fn take_pane(&mut self, pane: String, kind: String, language: Option<Language>, text: &str) {
        let Some(view) = self.collab.as_ref() else {
            return;
        };
        if view.index_of(&pane).is_some() {
            return;
        }
        let at = view
            .panes
            .partition_point(|entry| view.protocol.pane_order(&entry.pane, &pane).is_le());
        let name = format!("pane {pane}");
        // A pane Studio does not play still keeps its text in a file.
        let file_language = language.unwrap_or_default();
        let scene = match &view.stage {
            Stage::Joining { folder, hosting } => {
                let (folder, hosting) = (folder.clone(), *hosting);
                self.open_collab_set(&folder, &name, text, file_language, hosting)
            }
            Stage::InSet => self.add_pane_scene(&name, text, file_language, at),
        };
        let Some(scene) = scene else {
            return;
        };
        let Some(pushed) = self.scenes.get_mut(scene).map(|scene| {
            scene.editor.share_history(true);
            scene.editor.revision()
        }) else {
            return;
        };
        let Some(view) = self.collab.as_mut() else {
            return;
        };
        view.panes.insert(
            at,
            PaneScene {
                pane,
                scene,
                kind,
                language,
                pushed: Some(pushed),
                heard: None,
                played: None,
                evaluated: false,
            },
        );
        if std::mem::take(&mut view.adding)
            && let Some(index) = self.scenes.index_of(scene)
        {
            self.select_scene(index);
        }
        self.sync_reference_compat();
        self.refresh_set_panel(None);
        self.invalidate_maps();
        self.dirty_frame = true;
    }

    /// The session's first pane starts its set: a folder named for the
    /// server and the day, holding that pane's scene. The set from before
    /// is put down the way opening another set puts it down.
    fn open_collab_set(
        &mut self,
        folder: &str,
        scene: &str,
        text: &str,
        language: Language,
        hosting: bool,
    ) -> Option<SceneId> {
        if let Some(name) = self.score_not_on_disk() {
            self.leave_collab_session();
            self.status = format!("could not save {name:?} - left the shared session");
            return None;
        }
        let root = self.sets_root();
        let starter = crate::scenes::Starter { text, language };
        let set = match SceneSet::create_named_in(&root, folder, scene, starter) {
            Ok(set) => set,
            Err(error) => {
                self.leave_collab_session();
                self.set_error(
                    ErrorOwner::Interface,
                    format!(
                        "cannot make the session's set in {}: {error}",
                        root.display()
                    ),
                );
                return None;
            }
        };
        self.discard_pending_evaluation();
        if let Err(error) = self.handle_editor_effect(EditorEffect::Stop) {
            self.log.push(LogLevel::Warn, "session", error.to_string());
        }
        self.export_sheet = None;
        self.set_prompt = None;
        self.pending_switch = None;
        self.switch_set(set, "joined");
        let view = self.collab.as_mut()?;
        view.stage = Stage::InSet;
        let (name, _) = view.session.me();
        self.status = format!(
            "in {} as {name} · set {}",
            view.session.room(),
            self.scenes.name()
        );
        if hosting {
            self.copy_session_link();
        }
        self.lint_pending = true;
        Some(self.scenes.current().id)
    }

    /// A new pane joins the layout without taking the local caret.
    fn add_pane_scene(
        &mut self,
        name: &str,
        text: &str,
        language: Language,
        at: usize,
    ) -> Option<SceneId> {
        // Insert before the next neighbour in each view. Leave the local
        // tab order alone and keep panes the player closed off screen.
        let following = &self.collab.as_ref()?.panes[at..];
        let tab = following
            .first()
            .and_then(|entry| self.scenes.index_of(entry.scene))
            .unwrap_or_else(|| self.scenes.score_count());
        let slot = following
            .iter()
            .find_map(|entry| self.panes.position(entry.scene))
            .unwrap_or(self.panes.len());
        let current = self.scenes.current().id;
        match self.scenes.create_named(name, text, language) {
            Ok(id) => {
                self.scenes.move_tab(self.scenes.current_index(), tab);
                if let Some(index) = self.scenes.index_of(current) {
                    self.scenes.select(index);
                }
                self.end_pointer_gesture();
                self.panes.insert(slot, id);
                self.reconcile_panes();
                self.persist_manifest();
                Some(id)
            }
            Err(error) => {
                self.log.push(
                    LogLevel::Error,
                    "session",
                    format!("{name} has no scene here: {error}"),
                );
                self.status = format!("{name} has no scene here: {error}");
                None
            }
        }
    }

    /// What a pane holds changed: a language Studio plays is the scene's
    /// file language too.
    fn retarget_pane(&mut self, pane: &str, kind: String, language: Option<Language>) {
        let Some(view) = self.collab.as_mut() else {
            return;
        };
        let Some(at) = view.index_of(pane) else {
            return;
        };
        let entry = &mut view.panes[at];
        let scene = entry.scene;
        let stopped_playing = entry.language.is_some() && language.is_none();
        entry.kind = kind;
        entry.language = language;
        if stopped_playing {
            entry.heard = None;
            entry.played = None;
            entry.evaluated = false;
        }
        self.dirty_frame = true;
        self.sync_reference_compat();
        if language.is_none() {
            self.lint.remove(&scene);
            self.readiness.remove(&scene);
            if self.error_jump.is_some_and(|(id, _)| id == scene) {
                self.error_jump = None;
            }
            self.disarm_slider_for_scene(scene);
            if self.live_sliders.remove(&scene).is_some() {
                self.sync_scene_pins(scene);
                self.rebuild_slider_spans();
            }
        }
        if stopped_playing {
            self.withdraw_launches_of(scene);
            self.queue_remove_part(scene);
            return;
        }
        if let Some(language) = language
            && self
                .scenes
                .get(scene)
                .is_some_and(|scene| scene.language() != language)
        {
            self.set_language_of(scene, language);
        }
        if language.is_some() && self.scenes.current().id == scene {
            self.lint_pending = true;
            self.submit_lint();
        }
    }

    /// A pane left the session: its scene leaves the set, file and all.
    fn drop_pane(&mut self, pane: &str) {
        let Some(view) = self.collab.as_mut() else {
            return;
        };
        let Some(at) = view.index_of(pane) else {
            return;
        };
        let entry = &view.panes[at];
        let scene = entry.scene;
        let was_playable = entry.language.is_some();
        let was_active =
            entry.played.is_some() || entry.evaluated || self.playing_parts.contains_key(&scene);
        view.panes.remove(at);
        let emptied = view.panes.is_empty();
        if view.caret.is_some_and(|(caret, ..)| caret == scene) {
            view.caret = None;
        }
        view.note(None, "·", format!("pane {pane} removed"));
        self.withdraw_launches_of(scene);
        if was_playable && was_active {
            self.queue_remove_part(scene);
        }
        match self.scenes.delete_scene(scene) {
            Ok(_) => {
                self.forget_scene(scene);
                if let Some(slot) = self.panes.position(scene) {
                    self.panes.remove(slot);
                    let focused = self.panes[self.panes.focused()].scene;
                    if let Some(index) = self.scenes.index_of(focused) {
                        self.scenes.select(index);
                    }
                }
                self.reconcile_panes();
                self.land_on_current_scene();
                self.persist_manifest();
                self.refresh_set_panel(None);
            }
            Err(error) => {
                if let Some(kept) = self.scenes.get_mut(scene)
                    && kept.editor.history_is_shared()
                {
                    kept.editor.share_history(false);
                }
                self.log.push(
                    LogLevel::Warn,
                    "session",
                    format!("pane {pane} left the session, and its scene stays: {error}"),
                );
            }
        }
        if emptied {
            self.leave_collab_session();
            self.status = "every pane of the session was removed - left the session".into();
        }
    }

    /// Put text from the session into a pane's scene, each edit where it
    /// was made. An edit the editor cannot place starts the scene over from
    /// the session's whole text for the pane, so the two never drift apart.
    /// Returns whether each edit was placed.
    fn apply_room_edits(&mut self, id: SceneId, edits: Vec<ByteEdit>) -> bool {
        if edits.is_empty() {
            return true;
        }
        let moment = self.moment();
        let Some(scene) = self.scenes.get_mut(id) else {
            return true;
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
            if scene
                .editor
                .apply_remote_transaction(transaction, moment)
                .is_err()
            {
                placed = false;
                break;
            }
        }
        if !placed {
            let text = self
                .collab
                .as_ref()
                .and_then(|view| {
                    let pane = view.pane_of(id)?;
                    view.session.text(&pane.pane)
                })
                .unwrap_or_default()
                .to_owned();
            self.log.push(
                LogLevel::Warn,
                "session",
                "an edit from the session did not fit here - took the pane's whole text",
            );
            self.take_room_text(id, &text);
            return false;
        }
        self.after_room_text(id);
        true
    }

    /// Replace the scene's text with the session's. The caret stays where
    /// it was when that is still a place in the text, else goes to the
    /// start.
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
            .apply_remote_transaction(replace(caret), moment)
            .is_err()
            && let Err(error) = scene.editor.apply_remote_transaction(replace(0), moment)
        {
            let reason = format!("left the session because its text did not load: {error}");
            self.log.push(LogLevel::Error, "session", reason.clone());
            self.leave_collab_session();
            self.status = reason;
            return;
        }
        self.after_room_text(id);
    }

    /// The bookkeeping after the session changed a pane's text.
    fn after_room_text(&mut self, id: SceneId) {
        let Some(scene) = self.scenes.get_mut(id) else {
            return;
        };
        // A Vim Normal caret must stay on a character after the text moved.
        let _ = scene.editor.normalize_after_input();
        scene.dirty = true;
        let revision = scene.editor.revision();
        // The session has this text: it came from there. Invalidate the cached
        // caret because an equal-UTF-8 edit can still shift UTF-16 offsets.
        if let Some(view) = self.collab.as_mut() {
            if view.caret.is_some_and(|(scene, ..)| scene == id) {
                view.caret = None;
            }
            if let Some(pane) = view.panes.iter_mut().find(|pane| pane.scene == id) {
                pane.pushed = Some(revision);
            }
        }
        self.invalidate_maps();
        self.disarm_slider_for_scene(id);
        self.rebuild_slider_spans();
        if self.audible_scene == Some(id)
            && let Some(visual_rev) = self.visual_revision
        {
            self.install_virtual_rows(visual_rev);
        }
        self.lint_pending = true;
        self.submit_lint();
        // Another pane's `samples(...)` counts for the suggestions too.
        if self.reference_panel.is_some() {
            self.sync_reference_compat();
        }
    }

    /// Play what someone evaluated, once their text has arrived. Only text
    /// that everyone in the session can read plays: the pane's text, a
    /// block of it, or a panic. Anything else ends unplayed after the wait.
    fn play_heard_evaluations(&mut self) {
        let count = self.collab.as_ref().map_or(0, |view| view.panes.len());
        for at in 0..count {
            if self.queued_part_evaluations.len() >= 16 {
                break;
            }
            if let Some(update) = self.heard_update(at) {
                self.play_pane(update);
            }
        }
    }

    /// The update pane `at` owes an evaluation someone sent, once it may
    /// play.
    fn heard_update(&mut self, at: usize) -> Option<DeferredScoreUpdate> {
        let view = self.collab.as_mut()?;
        let pane = view.panes.get_mut(at)?;
        pane.language?;
        let scene = self.scenes.get(pane.scene)?;
        let revision = scene.editor.revision();
        {
            let heard = pane.heard.as_ref()?;
            if heard.checked == Some(revision) {
                if heard.at.elapsed() >= TEXT_WAIT
                    && let Some(heard) = pane.heard.take()
                {
                    self.log.push(
                        LogLevel::Warn,
                        "session",
                        format!(
                            "{} evaluated text the session does not have - it did not play",
                            heard.user
                        ),
                    );
                }
                return None;
            }
        }
        let heard = pane.heard.as_ref()?;
        let text = scene.editor.source();
        let arrived = text.trim_end() == heard.body.trim_end();
        let block = whole_line_slice(&text, &heard.body);
        let shown = arrived || heard.body.trim() == PANIC || block.is_some();
        if !shown {
            if heard.at.elapsed() >= TEXT_WAIT
                && let Some(heard) = pane.heard.take()
            {
                self.log.push(
                    LogLevel::Warn,
                    "session",
                    format!(
                        "{} evaluated text the session does not have - it did not play",
                        heard.user
                    ),
                );
            } else if let Some(heard) = pane.heard.as_mut() {
                heard.checked = Some(revision);
            }
            return None;
        }
        if pane
            .played
            .is_some_and(|played| played.elapsed() < PLAY_GAP)
        {
            return None;
        }
        let heard = pane.heard.take()?;
        pane.played = Some(Instant::now());
        let (id, revision) = (pane.scene, scene.editor.revision());
        let said = format!("{} evaluated pane {}", heard.user, pane.pane);
        // A block plays alone at the offsets it has in the editor: the
        // sliders and the highlights of the evaluation are bound to them.
        pane.evaluated = true;
        let source: Arc<str> = match block {
            _ if arrived => Arc::from(text),
            Some(block) => Arc::from(only_block(&text, block)),
            None => Arc::from(heard.body),
        };
        if self.scenes.current().id == id {
            self.begin_evaluation_feedback();
            self.status = said.clone();
        }
        self.log.push(LogLevel::Info, "session", said);
        Some(DeferredScoreUpdate {
            scene: id,
            revision,
            source,
            // Room evaluations land immediately without cancelling another
            // pane's pending quantised launch.
            request: LaunchRequest {
                in_place: true,
                ..LaunchRequest::default()
            },
            explicit: true,
            is_replay: false,
            // A remote peer's evaluation never writes, renames, or switches the
            // language of a local scene file.
            write_scene: false,
            source_kind: FROM_THE_ROOM,
        })
    }

    /// Play a pane's score. Every evaluation of a pane plays through this
    /// one call, a press here or one someone sent.
    fn play_pane(&mut self, update: DeferredScoreUpdate) {
        if update.source_kind == FROM_THE_ROOM {
            self.finish_score_update(update, false);
        } else if let PrebakePreparation::Ready(update) = self.prepare_prebakes_for_score(update) {
            self.finish_score_update(update, false);
        }
    }

    /// The update key in the collab view: a pane plays here and for
    /// everyone in the session. A scene that is no pane, or a pane Studio
    /// does not play, says why instead.
    pub(super) fn evaluate_pane(&mut self, update: DeferredScoreUpdate) {
        let refusal = match self
            .collab
            .as_ref()
            .and_then(|view| view.pane_of(update.scene))
        {
            None => Some("this scene is not a pane of the shared session".to_owned()),
            Some(pane) if pane.language.is_none() => Some(format!(
                "pane {} holds {} · Studio does not play it",
                pane.pane,
                view::collab_kind_label(&pane.kind)
            )),
            Some(_) => None,
        };
        match refusal {
            Some(reason) => {
                self.finish_evaluation_feedback(false);
                self.status = reason;
                self.dirty_frame = true;
            }
            None => self.play_pane(update),
        }
    }

    /// An evaluation this person made in a pane plays for everyone in the
    /// session. The same text goes out again too: someone may have stopped,
    /// joined since, or missed the last one.
    pub(super) fn share_evaluation(&mut self, scene: SceneId, source: &str, kind: &str) {
        if kind == FROM_THE_ROOM {
            return;
        }
        let Some(view) = self.collab.as_mut() else {
            return;
        };
        let Some(at) = view.panes.iter().position(|pane| pane.scene == scene) else {
            return;
        };
        let id = view.panes[at].pane.clone();
        if !view.session.publish_evaluation(&id, source) {
            return;
        }
        view.panes[at].evaluated = true;
        let (name, colour) = view.session.me();
        let (text, colour) = (format!("{name} ran pane {id}"), hex_colour(colour));
        view.note(colour, "▶", text);
    }

    /// New scene in the collab view: an empty pane is there to be written,
    /// so it takes the screen. Else the session gets a pane for everyone,
    /// in the language of the pane on screen.
    pub(super) fn new_pane(&mut self) {
        let Some(view) = self.collab.as_mut() else {
            return;
        };
        let empty = view
            .panes
            .iter()
            .find(|pane| {
                self.scenes
                    .get(pane.scene)
                    .is_some_and(|scene| scene.is_blank())
            })
            .map(|pane| (pane.scene, pane.pane.clone()));
        if let Some((scene, pane)) = empty {
            if let Some(index) = self.scenes.index_of(scene) {
                self.select_scene(index);
            }
            self.status = format!("pane {pane} is empty - write here");
            self.dirty_frame = true;
            return;
        }
        self.add_shared_pane();
    }

    /// Add pane explicitly asks for another pane, even in a blank room.
    pub(super) fn add_shared_pane(&mut self) {
        let Some(view) = self.collab.as_mut() else {
            return;
        };
        let most = view.protocol.max_panes();
        if view.panes.len() >= most {
            self.status = format!("{most} panes, the most a session holds");
            self.dirty_frame = true;
            return;
        }
        let language = view
            .pane_of(self.scenes.current().id)
            .and_then(|pane| pane.language)
            .unwrap_or(Language::Strudel);
        self.status = match view.session.add_pane(language) {
            Ok(()) => {
                view.adding = true;
                "adding a pane for everyone…".into()
            }
            Err(reason) => reason,
        };
        self.dirty_frame = true;
    }

    /// Delete on the set panel line of `path`, asked or `confirmed`. A
    /// pane's scene goes for everyone, so the session removes it: at once
    /// when it is empty, after the question when it holds text. Returns
    /// false for a file that is no pane's, which deletes as any score does.
    pub(super) fn delete_pane_line(&mut self, path: &std::path::Path, confirmed: bool) -> bool {
        let Some(view) = self.collab.as_mut() else {
            return false;
        };
        let Some((pane, blank)) = self
            .scenes
            .scores()
            .find(|scene| scene.path == path)
            .and_then(|scene| Some((view.pane_of(scene.id)?.pane.clone(), scene.is_blank())))
        else {
            return false;
        };
        let asked = !confirmed && !blank;
        let said = if view.panes.len() == 1 {
            Err("a shared session keeps at least one pane".to_owned())
        } else if asked {
            view.session.removable(&pane)
        } else {
            view.session.remove_pane(&pane)
        };
        let question = asked && said.is_ok();
        self.status = match said {
            Ok(()) if asked => {
                format!(
                    "remove pane {pane} and its text for everyone? Enter removes it · Esc keeps it"
                )
            }
            Ok(()) => format!("removed pane {pane} for everyone"),
            Err(reason) => reason,
        };
        if let Some(panel) = self.set_panel.as_mut() {
            panel.error = None;
            panel.deleting = question.then_some(panel.selected);
        }
        self.dirty_frame = true;
        true
    }
}

/// The bytes of `text` that `body` names, when `body` less its blank first
/// and last lines is a run of whole lines of `text`. A part of a line is
/// refused, such as a line with its `//` marker stripped. Spaces at the end
/// of a line do not count, as for the whole text.
fn whole_line_slice(text: &str, body: &str) -> Option<std::ops::Range<usize>> {
    let body_lines: Vec<&str> = body.lines().map(str::trim_end).collect();
    let first = body_lines.iter().position(|line| !line.is_empty())?;
    let last = body_lines.iter().rposition(|line| !line.is_empty())?;
    let body_lines = &body_lines[first..=last];
    let mut start = 0;
    let text_lines: Vec<(usize, &str)> = text
        .split_inclusive('\n')
        .map(|line| {
            let at = start;
            start += line.len();
            (at, line.trim_end())
        })
        .collect();
    let window = text_lines.windows(body_lines.len()).find(|window| {
        !starts_in_block_comment(text, window[0].0)
            && window
                .iter()
                .zip(body_lines)
                .all(|((_, line), wanted)| line == wanted)
    })?;
    let (from, _) = window[0];
    let (last_at, last_line) = window[window.len() - 1];
    Some(from..last_at + last_line.len())
}

/// Whether byte offset `at` sits inside an unclosed `/* ... */` block comment.
fn starts_in_block_comment(text: &str, at: usize) -> bool {
    let bytes = &text.as_bytes()[..at.min(text.len())];
    let mut i = 0;
    let mut in_block = false;
    let mut in_line = false;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if in_line {
            if b == b'\n' {
                in_line = false;
            }
            i += 1;
            continue;
        }
        if in_block {
            if b == b'*' && bytes.get(i + 1) == Some(&b'/') {
                in_block = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q || (q != b'`' && b == b'\n') {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            in_block = true;
            i += 2;
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            in_line = true;
            i += 2;
        } else if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            i += 1;
        } else {
            i += 1;
        }
    }
    in_block
}

/// `text` with each character outside `block` as spaces of the same byte
/// length. Line ends stay.
fn only_block(text: &str, block: std::ops::Range<usize>) -> String {
    let mut alone = String::with_capacity(text.len());
    for (at, character) in text.char_indices() {
        if block.contains(&at) || matches!(character, '\n' | '\r') {
            alone.push(character);
        } else {
            alone.extend(std::iter::repeat_n(' ', character.len_utf8()));
        }
    }
    alone
}

/// A person's colour as the room gives it, such as `#30bced`.
fn hex_colour(text: &str) -> Option<Color> {
    crate::theme::parse_color(text)
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use crossterm::event::{KeyCode, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::Modifier;
    use ratatui::widgets::Widget;
    use rustel_transpiler::Language;

    use crate::app::tests::support::{app_over, press};
    use crate::app::{LiveSliderSet, SetPrompt};
    use crate::collab::{ByteEdit, CollabDialect, CollabEvent, CollabStatus, Peer};
    use crate::editor::{ByteOffset, Edit, EditOrigin, HistoryMoment, Transaction};
    use crate::menu::MenuAction;
    use crate::reference::{Reference, ReferencePanel, ReferenceView};
    use crate::scenes::SceneId;
    use crate::theme::Theme;

    /// What the scripted session hands out with its next poll.
    struct ScriptedStep {
        peers: Option<Vec<Peer>>,
        status: Option<CollabStatus>,
        event: CollabEvent,
    }

    impl ScriptedStep {
        fn event(event: CollabEvent) -> Self {
            Self {
                peers: None,
                status: None,
                event,
            }
        }
    }

    type Script = Rc<RefCell<VecDeque<ScriptedStep>>>;
    type Published = Rc<RefCell<Vec<(String, String)>>>;

    /// A session with no network. It keeps each pane's text, numbers and
    /// removes panes as a relay does, and records what Studio sends.
    struct ScriptedRoom {
        left: Rc<Cell<bool>>,
        status: CollabStatus,
        subset: CollabDialect,
        peers: Vec<Peer>,
        script: Script,
        published: Published,
        panes: Vec<(String, String)>,
        pending: Vec<CollabEvent>,
    }

    impl crate::collab::Session for ScriptedRoom {
        fn poll(&mut self) -> Vec<CollabEvent> {
            let mut events = std::mem::take(&mut self.pending);
            while let Some(step) = self.script.borrow_mut().pop_front() {
                if let Some(peers) = step.peers {
                    self.peers = peers;
                }
                if let Some(status) = step.status {
                    self.status = status;
                }
                match &step.event {
                    CollabEvent::PaneAdded { pane, text, .. } => {
                        self.panes.push((pane.clone(), text.clone()));
                    }
                    CollabEvent::PaneRemoved { pane } => self.panes.retain(|(id, _)| id != pane),
                    _ => {}
                }
                events.push(step.event);
            }
            events
        }
        fn push_text(&mut self, pane: &str, text: &str) {
            if let Some((_, kept)) = self.panes.iter_mut().find(|(id, _)| id == pane) {
                *kept = text.to_owned();
            }
        }
        fn push_caret(&mut self, _: &str, _: usize, _: usize) {}
        fn undo(&mut self, _: &str) -> Option<Vec<ByteEdit>> {
            None
        }
        fn redo(&mut self, _: &str) -> Option<Vec<ByteEdit>> {
            None
        }
        fn add_pane(&mut self, language: Language) -> Result<(), String> {
            let next = self
                .panes
                .iter()
                .filter_map(|(id, _)| id.parse::<u32>().ok())
                .max()
                .unwrap_or(0)
                + 1;
            self.panes.push((next.to_string(), String::new()));
            self.pending.push(CollabEvent::PaneAdded {
                pane: next.to_string(),
                kind: "strudel".into(),
                language: Some(language),
                text: String::new(),
            });
            Ok(())
        }
        fn removable(&self, pane: &str) -> Result<(), String> {
            match self.panes.last() {
                Some((last, _)) if last == pane => Ok(()),
                _ => Err("this server removes only the last pane".into()),
            }
        }
        fn remove_pane(&mut self, pane: &str) -> Result<(), String> {
            self.removable(pane)?;
            self.panes.pop();
            self.pending.push(CollabEvent::PaneRemoved {
                pane: pane.to_owned(),
            });
            Ok(())
        }
        fn publish_evaluation(&mut self, pane: &str, body: &str) -> bool {
            self.published
                .borrow_mut()
                .push((pane.to_owned(), body.to_owned()));
            true
        }
        fn leave(self: Box<Self>) {
            self.left.set(true);
        }
        fn status(&self) -> &CollabStatus {
            &self.status
        }
        fn is_joined(&self) -> bool {
            true
        }
        fn subset(&self) -> CollabDialect {
            self.subset
        }
        fn peers(&self) -> &[Peer] {
            &self.peers
        }
        fn me(&self) -> (&str, &str) {
            ("sam", "#30bced")
        }
        fn room(&self) -> &str {
            "jam"
        }
        fn link(&self) -> &str {
            "https://flok.cc/s/jam"
        }
        fn text(&self, pane: &str) -> Option<&str> {
            self.panes
                .iter()
                .find(|(id, _)| id == pane)
                .map(|(_, text)| text.as_str())
        }
        fn details(&self) -> Vec<(&'static str, String)> {
            Vec::new()
        }
    }

    /// The handles a test keeps on its scripted session.
    struct Room {
        left: Rc<Cell<bool>>,
        script: Script,
        published: Published,
    }

    impl Room {
        fn push(&self, event: CollabEvent) {
            self.script
                .borrow_mut()
                .push_back(ScriptedStep::event(event));
        }
    }

    fn peer(client: u64, name: &str, pane: Option<&str>, caret: Option<(usize, usize)>) -> Peer {
        Peer {
            client,
            name: name.into(),
            colour: "#ee6352".into(),
            pane: pane.map(str::to_owned),
            caret,
        }
    }

    fn pane(pane: &str, language: Option<Language>, text: &str) -> CollabEvent {
        CollabEvent::PaneAdded {
            pane: pane.into(),
            kind: if language.is_some() {
                "strudel"
            } else {
                "hydra"
            }
            .into(),
            language,
            text: text.into(),
        }
    }

    /// Attach a scripted session, as hosting or joining does, with the
    /// sets folder inside the test's folder.
    fn attach(
        app: &mut crate::app::App,
        dir: &std::path::Path,
        subset: CollabDialect,
        peers: Vec<Peer>,
        hosting: bool,
    ) -> Room {
        app.prefs.sets_directory = Some(dir.join("sets").display().to_string());
        let left = Rc::new(Cell::new(false));
        let script: Script = Rc::default();
        let published: Published = Rc::default();
        let mut server = crate::prefs::default_collab_server();
        server.dialect = subset;
        app.attach_collab(
            Box::new(ScriptedRoom {
                left: Rc::clone(&left),
                status: CollabStatus::Connected,
                subset,
                peers,
                script: Rc::clone(&script),
                published: Rc::clone(&published),
                panes: Vec::new(),
                pending: Vec::new(),
            }),
            crate::collab::protocol("relay"),
            &server,
            hosting,
        );
        Room {
            left,
            script,
            published,
        }
    }

    /// Join a session whose document holds `panes`, as pane id and text.
    fn joined(
        app: &mut crate::app::App,
        dir: &std::path::Path,
        subset: CollabDialect,
        peers: Vec<Peer>,
        panes: &[(&str, &str)],
    ) -> Room {
        let room = attach(app, dir, subset, peers, false);
        room.push(CollabEvent::Joined { focus: None });
        for (id, text) in panes {
            room.push(pane(id, Some(Language::Strudel), text));
        }
        app.pump_collab();
        room
    }

    fn scene_names(app: &crate::app::App) -> Vec<String> {
        app.scenes.scores().map(|scene| scene.name()).collect()
    }

    fn scene_named(app: &crate::app::App, name: &str) -> Option<SceneId> {
        app.scenes
            .scores()
            .find(|scene| scene.name() == name)
            .map(|scene| scene.id)
    }

    fn select(app: &mut crate::app::App, name: &str) {
        let id = scene_named(app, name).expect("scene");
        let index = app.scenes.index_of(id).expect("index");
        app.select_scene(index);
    }

    fn set_text(app: &mut crate::app::App, scene: SceneId, source: &str) {
        let editor = &mut app.scenes.get_mut(scene).expect("scene").editor;
        let len = editor.source().len();
        editor
            .apply_transaction(
                Transaction {
                    edits: vec![Edit {
                        range: ByteOffset(0)..ByteOffset(len),
                        insert: source.to_owned(),
                    }],
                    selection_after: None,
                    origin: EditOrigin::Programmatic,
                },
                HistoryMoment(1),
            )
            .expect("replace source");
    }

    fn set_current_text(app: &mut crate::app::App, source: &str) {
        let scene = app.scenes.current().id;
        set_text(app, scene, source);
    }

    fn text_of(app: &crate::app::App, name: &str) -> String {
        let id = scene_named(app, name).expect("scene");
        app.scenes.get(id).expect("scene").editor.source()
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

    fn paint_frame(app: &mut crate::app::App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
        terminal
            .draw(|frame| app.paint_into(frame, Instant::now()).expect("paint frame"))
            .expect("draw frame");
        buffer_text(terminal.backend().buffer())
    }

    fn evaluate(app: &mut crate::app::App) {
        app.evaluate_with(crate::app::LaunchRequest::default())
            .expect("evaluate");
    }

    fn queued(app: &crate::app::App) -> bool {
        !app.inflight.is_empty() || app.pending_evaluation.is_some()
    }

    fn origin_sent(app: &mut crate::app::App) -> rustel_runtime::ScoreOrigin {
        app.inflight.clear();
        app.pending_evaluation = None;
        evaluate(app);
        // A busy engine leaves it waiting here.
        app.pending_evaluation
            .iter()
            .chain(app.inflight.values())
            .next()
            .map(|queued| queued.origin)
            .expect("an evaluation was queued")
    }

    #[test]
    fn hosting_makes_a_set_named_after_the_server_with_pane_one() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        // A language a session does not play starts a Strudel pane.
        app.set_scene_language(Language::Tidal);
        app.new_collab_session();
        assert!(matches!(
            &app.pending_session,
            Some(super::PendingSession::New { room, language: Language::Strudel, .. })
                if room.starts_with("rustel-")
        ));
        assert!(matches!(app.set_prompt, Some((SetPrompt::CollabName, _))));
        app.close_set_prompt();

        let before = app.scenes.directory().to_path_buf();
        let room = attach(&mut app, dir.path(), CollabDialect::Strudel, vec![], true);
        assert_eq!(app.scenes.directory(), before, "the set stays until a pane");
        assert_eq!(app.status, "joining jam…");
        room.push(CollabEvent::Joined { focus: None });
        room.push(pane("1", Some(Language::Strudel), ""));
        app.pump_collab();

        assert_eq!(
            app.scenes.name(),
            format!("flok-collab-{}", crate::app::today())
        );
        assert_eq!(
            app.scenes.directory().parent(),
            Some(dir.path().join("sets").as_path())
        );
        assert_eq!(scene_names(&app), ["pane 1"]);
        assert!(app.current_scene_capabilities().in_room);
        assert_eq!(
            app.status,
            "copied https://flok.cc/s/jam - send it to the others"
        );
        assert_eq!(
            super::collab_set_folder("Studio Jam!", "2026-12-10"),
            "studio-jam-collab-2026-12-10"
        );
    }

    #[test]
    fn joining_makes_one_scene_per_pane_and_a_peer_edit_lands_in_its_pane() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        let room = joined(
            &mut app,
            dir.path(),
            CollabDialect::Strudel,
            vec![peer(7, "ana", Some("2"), Some((3, 3)))],
            &[("1", "$: s(\"bd\")"), ("2", "$: s(\"hh\")")],
        );
        assert_eq!(scene_names(&app), ["pane 1", "pane 2"]);
        assert_eq!(text_of(&app, "pane 2"), "$: s(\"hh\")");

        room.push(CollabEvent::Edits {
            pane: "2".into(),
            edits: vec![ByteEdit {
                at: 0,
                delete: 0,
                insert: "// ana\n".into(),
            }],
        });
        app.pump_collab();
        assert_eq!(text_of(&app, "pane 2"), "// ana\n$: s(\"hh\")");
        assert_eq!(text_of(&app, "pane 1"), "$: s(\"bd\")");

        // A peer's caret shows only in the pane it is in.
        let one = scene_named(&app, "pane 1").expect("pane 1");
        let two = scene_named(&app, "pane 2").expect("pane 2");
        assert!(app.peer_marks_for(one).iter().all(|mark| mark.own));
        assert!(
            app.peer_marks_for(two)
                .iter()
                .any(|mark| mark.name == "ana")
        );
    }

    #[test]
    fn joined_and_live_panes_share_the_editor_without_taking_the_caret() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        let room = attach(&mut app, dir.path(), CollabDialect::Strudel, vec![], false);
        room.push(CollabEvent::Joined {
            focus: Some("10".into()),
        });
        room.push(pane("1", Some(Language::Strudel), "// left"));
        room.push(pane("10", Some(Language::Strudel), "// right"));
        app.pump_collab();
        let left = scene_named(&app, "pane 1").expect("left");
        let right = scene_named(&app, "pane 10").expect("right");
        assert_eq!(app.panes.scenes(), [left, right]);
        assert_eq!(app.scenes.current().id, right);
        app.panes.mark_playing();

        room.push(pane("2", Some(Language::Strudel), "// middle"));
        app.pump_collab();
        let middle = scene_named(&app, "pane 2").expect("middle");
        assert_eq!(scene_names(&app), ["pane 1", "pane 2", "pane 10"]);
        assert_eq!(app.panes.scenes(), [left, middle, right]);
        assert_eq!(app.panes.playing(), Some(2));
        assert_eq!(app.scenes.current().id, right);
        let frame = paint_frame(&mut app, 160, 40);
        for source in ["// left", "// middle", "// right"] {
            assert!(frame.contains(source), "{source} missing from {frame}");
        }
        assert!(paint_frame(&mut app, 48, 18).contains("// right"));

        // When the tab order differs, focus goes to the adjacent pane.
        assert!(app.scenes.move_tab(2, 0));
        select(&mut app, "pane 2");
        room.push(CollabEvent::PaneRemoved { pane: "2".into() });
        app.pump_collab();
        assert_eq!(app.panes.scenes(), [left, right]);
        assert_eq!(app.panes.playing(), Some(1));
        assert_eq!(app.scenes.current().id, right);
    }

    #[test]
    fn a_remote_pane_preserves_local_tab_order_and_closed_panes() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        let room = joined(
            &mut app,
            dir.path(),
            CollabDialect::Strudel,
            vec![],
            &[("1", ""), ("2", "")],
        );
        app.close_pane();
        assert!(app.scenes.move_tab(1, 0));
        room.push(pane("3", Some(Language::Strudel), ""));
        app.pump_collab();
        assert_eq!(scene_names(&app), ["pane 2", "pane 1", "pane 3"]);
        let second = scene_named(&app, "pane 2").expect("second");
        let third = scene_named(&app, "pane 3").expect("third");
        assert_eq!(app.panes.scenes(), [second, third]);
        assert_eq!(app.scenes.current().id, second);
    }

    #[test]
    fn remote_edits_do_not_drag_the_local_caret() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        let room = joined(
            &mut app,
            dir.path(),
            CollabDialect::Strudel,
            vec![],
            &[("1", "s(\"bd\")\nnote(\"c3 e3 g3\")\n")],
        );
        app.scenes
            .current_mut()
            .editor
            .set_selection(crate::editor::Selection::caret(ByteOffset(8)))
            .expect("place local caret");
        let head = |app: &crate::app::App| app.scenes.current().editor.primary_selection().head;
        for (at, insert, expected) in [(8, "// bob\n", 8), (20, ".lpf(800)", 8), (0, "$: ", 11)] {
            room.push(CollabEvent::Edits {
                pane: "1".into(),
                edits: vec![ByteEdit {
                    at,
                    delete: 0,
                    insert: insert.into(),
                }],
            });
            app.pump_collab();
            assert_eq!(head(&app), ByteOffset(expected), "an insert at {at}");
        }
    }

    #[test]
    fn new_scene_selects_an_empty_pane_or_adds_one_up_to_the_most() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        let _room = joined(
            &mut app,
            dir.path(),
            CollabDialect::Strudel,
            vec![],
            &[("1", "$: s(\"bd\")"), ("2", "")],
        );
        select(&mut app, "pane 1");
        app.new_scene(false);
        assert_eq!(app.scenes.current().name(), "pane 2");
        assert_eq!(app.status, "pane 2 is empty - write here");

        for number in 3..=8 {
            let current = app.scenes.current().id;
            set_text(&mut app, current, "$: s(\"hh\")");
            app.new_scene(false);
            app.pump_collab();
            assert_eq!(app.scenes.current().name(), format!("pane {number}"));
        }
        let names: Vec<String> = (1..=8).map(|number| format!("pane {number}")).collect();
        assert_eq!(scene_names(&app), names);
        assert_eq!(app.panes.len(), 8);
        let current = app.scenes.current().id;
        set_text(&mut app, current, "$: s(\"cp\")");
        app.new_scene(false);
        assert_eq!(app.status, "8 panes, the most a session holds");
    }

    #[test]
    fn deleting_removes_only_the_last_pane_and_asks_when_it_has_text() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        let _room = joined(
            &mut app,
            dir.path(),
            CollabDialect::Strudel,
            vec![],
            &[("1", "$: s(\"bd\")"), ("2", "$: s(\"hh\")"), ("3", "")],
        );
        select(&mut app, "pane 1");
        app.dispatch_menu_action(MenuAction::DeleteScene)
            .expect("delete");
        app.pump_collab();
        assert_eq!(app.status, "this server removes only the last pane");
        assert_eq!(scene_names(&app).len(), 3);

        // An empty pane goes at once, file and all.
        select(&mut app, "pane 3");
        let file = app.scenes.current().path.clone();
        app.dispatch_menu_action(MenuAction::DeleteScene)
            .expect("delete");
        app.pump_collab();
        assert_eq!(scene_names(&app), ["pane 1", "pane 2"]);
        assert!(!file.exists());

        // A pane with text asks once.
        select(&mut app, "pane 2");
        app.dispatch_menu_action(MenuAction::DeleteScene)
            .expect("delete");
        assert!(
            app.status
                .starts_with("remove pane 2 and its text for everyone?")
        );
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        app.pump_collab();
        assert_eq!(scene_names(&app), ["pane 1"]);
    }

    #[test]
    fn a_peer_evaluation_plays_only_text_its_pane_has() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        let room = joined(
            &mut app,
            dir.path(),
            CollabDialect::Rustel,
            vec![],
            &[("1", "$: s(\"bd\")")],
        );
        room.push(pane("2", None, "osc().out()"));
        app.pump_collab();
        let plays = |app: &mut crate::app::App, pane: &str, body: &str| {
            app.inflight.clear();
            app.pending_evaluation = None;
            room.push(CollabEvent::Evaluated {
                pane: pane.into(),
                user: "mallory".into(),
                body: body.into(),
            });
            app.pump_collab();
            for scene in app.collab.as_mut().expect("in a session").panes.iter_mut() {
                scene.played = None;
                if let Some(heard) = scene.heard.as_mut() {
                    heard.at = Instant::now() - super::TEXT_WAIT;
                }
            }
            app.pump_collab();
            queued(app)
        };
        assert!(!plays(&mut app, "1", "await loadCsound(`instr 1\nendin`)"));
        assert!(plays(&mut app, "1", "$: s(\"bd\")"));
        assert!(!plays(&mut app, "2", "osc().out()"));

        // Update on a pane Studio does not play says why.
        select(&mut app, "pane 2");
        app.inflight.clear();
        app.pending_evaluation = None;
        evaluate(&mut app);
        assert!(!queued(&app));
        assert_eq!(app.status, "pane 2 holds hydra · Studio does not play it");
    }

    #[test]
    fn mixed_flok_panes_show_their_targets_on_join_and_retarget() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        let room = attach(&mut app, dir.path(), CollabDialect::Strudel, vec![], false);
        room.push(CollabEvent::Joined {
            focus: Some("2".into()),
        });
        room.push(pane("1", Some(Language::Strudel), "s('bd')"));
        room.push(pane("2", None, "osc().out()"));
        app.pump_collab();
        let hydra = scene_named(&app, "pane 2").expect("Hydra pane");
        select(&mut app, "pane 1");
        if !app.panes.shows(hydra) {
            app.open_pane();
        }
        let slot = app.panes.position(hydra).expect("Hydra pane is visible");
        app.focus_pane(slot);
        assert_eq!(app.collab_target(hydra), Some(("hydra", false)));
        assert!(!app.holds_strudel());
        let original = app.editor().source();
        app.format_current_selection();
        assert_eq!(app.editor().source(), original);
        let frame = paint_frame(&mut app, 130, 34);
        assert!(frame.contains("pane 1 · strudel"), "{frame}");
        assert!(frame.contains("pane 2 · hydra"), "{frame}");
        assert!(frame.contains("edit and sync only"), "{frame}");

        app.toggle_reference_browse();
        assert!(app.reference_panel.is_none());
        assert_eq!(app.status, "hydra is edit and sync only");
        app.toggle_reference_at_caret();
        assert!(app.reference_panel.is_none());
        assert_eq!(app.status, "hydra is edit and sync only");

        set_text(&mut app, hydra, "await loadCsound('x')");
        assert!(!app.current_scene_uses_rustel_dialect());
        set_text(&mut app, hydra, "samples('github:user/other')");
        assert!(app.session_imports().is_empty());
        let checked = Cell::new(false);
        app.ask_for_imports(hydra, |_, _| {
            checked.set(true);
            false
        });
        assert!(!checked.get());
        app.refresh_readiness(hydra);
        assert!(!app.readiness.contains_key(&hydra));
        app.jump_to_first_error();
        assert!(app.error_jump.is_none());
        assert_eq!(app.status, "hydra is edit and sync only");

        app.focus_pane(0);
        app.set_reference_panel(Some(ReferencePanel::browse(&app.reference)));
        assert!(app.reference_panel.is_some());
        app.focus_pane(slot);
        assert!(app.reference_panel.is_none());

        set_text(&mut app, hydra, "osc(2).out()");
        app.pump_collab();
        assert_eq!(
            app.collab.as_ref().expect("room").session.text("2"),
            Some("osc(2).out()")
        );
        app.inflight.clear();
        app.pending_evaluation = None;
        evaluate(&mut app);
        assert!(!queued(&app));
        assert!(room.published.borrow().is_empty());

        room.push(CollabEvent::PaneRetargeted {
            pane: "2".into(),
            kind: "dummy".into(),
            language: None,
        });
        app.pump_collab();
        assert_eq!(app.collab_target(hydra), Some(("dummy", false)));
        assert!(paint_frame(&mut app, 130, 34).contains("pane 2 · dummy"));

        room.push(CollabEvent::PaneRetargeted {
            pane: "2".into(),
            kind: "strudel".into(),
            language: Some(Language::Strudel),
        });
        app.pump_collab();
        assert_eq!(app.collab_target(hydra), Some(("strudel", true)));
        assert!(paint_frame(&mut app, 130, 34).contains("pane 2 · strudel"));
        let deadline = Instant::now() + Duration::from_secs(3);
        while !app.lint.contains_key(&hydra) && Instant::now() < deadline {
            app.drain_lint();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(app.lint.contains_key(&hydra), "retargeted text is checked");
    }

    #[test]
    fn unsupported_flok_target_drops_live_strudel_controls() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        let source = "$: s(\"bd\").velocity(slider(0.5, 0, 1))";
        let room = joined(
            &mut app,
            dir.path(),
            CollabDialect::Strudel,
            vec![],
            &[("1", source)],
        );
        let scene = scene_named(&app, "pane 1").expect("Strudel pane");
        let revision = app.scenes.get(scene).expect("scene").editor.revision();
        app.live_sliders.insert(
            scene,
            LiveSliderSet {
                revision,
                sliders: rustel_runtime::ui_events::literal_sliders(source),
            },
        );
        assert!(!app.live_chips(scene).is_empty());
        app.error_jump = Some((scene, revision));
        app.readiness.entry(scene).or_default();
        app.set_reference_panel(Some(ReferencePanel::browse(&app.reference)));
        assert!(app.reference_panel.is_some());

        room.push(CollabEvent::PaneRetargeted {
            pane: "1".into(),
            kind: "hydra".into(),
            language: None,
        });
        app.pump_collab();
        assert!(app.live_chips(scene).is_empty());
        assert!(!app.live_sliders.contains_key(&scene));
        assert!(app.error_jump.is_none());
        assert!(!app.readiness.contains_key(&scene));
        assert!(app.reference_panel.is_none());
    }

    #[test]
    fn each_update_on_a_pane_plays_it_and_sends_it_to_that_pane() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        app.ui_settings.auto_evaluate = true;
        let room = joined(
            &mut app,
            dir.path(),
            CollabDialect::Strudel,
            vec![],
            &[("1", "$: s(\"bd\")"), ("2", "$: s(\"hh\")")],
        );
        select(&mut app, "pane 2");
        evaluate(&mut app);
        assert!(queued(&app));
        assert_eq!(
            room.published.borrow().as_slice(),
            [("2".to_owned(), "$: s(\"hh\")".to_owned())]
        );

        // The same text again plays for everyone again.
        app.inflight.clear();
        app.pending_evaluation = None;
        evaluate(&mut app);
        assert!(queued(&app));
        assert_eq!(room.published.borrow().len(), 2);

        // Typing in a pane never arms auto evaluate.
        let scene = app.scenes.current().id;
        let before = app.scenes.current().editor.revision();
        set_text(&mut app, scene, "$: s(\"hh*2\")");
        app.auto_evaluate_due = false;
        app.after_edit(scene, before, false);
        assert!(!app.auto_evaluate_due);
    }

    #[test]
    fn leaving_keeps_the_set_and_its_scores_run_as_your_own() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        let room = joined(
            &mut app,
            dir.path(),
            CollabDialect::Strudel,
            vec![],
            &[("1", "$: s(\"bd\")"), ("2", "$: s(\"hh\")")],
        );
        let set = app.scenes.name();
        assert_eq!(origin_sent(&mut app), rustel_runtime::ScoreOrigin::Shared);

        app.dispatch_menu_action(MenuAction::LeaveCollab)
            .expect("leave");
        assert!(matches!(
            app.set_prompt,
            Some((SetPrompt::ConfirmLeaveCollab, _))
        ));
        assert!(!room.left.get(), "the question comes first");
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);

        assert!(room.left.get());
        assert!(app.collab.is_none());
        assert_eq!(app.scenes.name(), set);
        assert_eq!(scene_names(&app), ["pane 1", "pane 2"]);
        assert_eq!(
            app.current_scene_capabilities(),
            crate::collab::SceneCapabilities::FULL
        );
        assert!(!app.scenes.current().editor.history_is_shared());
        assert_eq!(origin_sent(&mut app), rustel_runtime::ScoreOrigin::Own);
    }

    #[test]
    fn local_only_actions_are_greyed_and_refuse_with_one_line() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        let _room = joined(
            &mut app,
            dir.path(),
            CollabDialect::Rustel,
            vec![],
            &[("1", "$: s(\"bd\")")],
        );
        let enabled = |app: &crate::app::App, action: MenuAction| {
            app.menus()
                .iter()
                .flat_map(|menu| menu.items.iter())
                .find(|item| item.id() == Some(action))
                .unwrap_or_else(|| panic!("missing {action:?}"))
                .enabled
        };
        for locked in [
            MenuAction::NewSet,
            MenuAction::OpenSet,
            MenuAction::OpenRecent,
            MenuAction::NewSession,
            MenuAction::ImportMidi,
            MenuAction::DuplicateScene,
            MenuAction::RenameScene,
            MenuAction::CloseScene,
            MenuAction::LearnPad,
            MenuAction::SceneRewind,
            MenuAction::SceneLanguage(Language::Mondo),
            MenuAction::RewindUpdate,
            MenuAction::RecordSample,
            MenuAction::Export,
            MenuAction::CopyWithPrebakes,
            MenuAction::GlobalPrebake,
            MenuAction::LocalPrebake,
            MenuAction::HostCollab,
            MenuAction::JoinCollab,
        ] {
            assert!(!enabled(&app, locked), "{locked:?} is greyed");
        }
        for kept in [
            MenuAction::SaveScene,
            MenuAction::Record,
            MenuAction::NewScene,
            MenuAction::DeleteScene,
            MenuAction::ThemePicker,
            MenuAction::Devices,
            MenuAction::Mixer,
            MenuAction::LeaveCollab,
            MenuAction::CollabPanel,
        ] {
            assert!(enabled(&app, kept), "{kept:?} stays");
        }

        let scene = app.scenes.current().id;
        app.dispatch_menu_action(MenuAction::OpenSet)
            .expect("open set");
        assert!(app.set_prompt.is_none());
        assert_eq!(app.status, "leave the shared session to open another set");
        app.dispatch_menu_action(MenuAction::CloseScene)
            .expect("close");
        assert!(app.scenes.get(scene).is_some());
        assert_eq!(app.status, "a pane's tab stays open in a shared session");
        app.dispatch_menu_action(MenuAction::Export)
            .expect("export");
        assert!(app.export_sheet.is_none());
        app.dispatch_menu_action(MenuAction::RenameScene)
            .expect("rename");
        assert_eq!(app.status, "a pane keeps its name in a shared session");
        app.evaluate_with(crate::app::LaunchRequest {
            rewind: true,
            ..Default::default()
        })
        .expect("rewind update");
        assert!(!queued(&app));
        assert_eq!(app.status, "rewind is off in a shared session");

        app.leave_collab_session();
        assert!(enabled(&app, MenuAction::OpenSet));
        assert!(enabled(&app, MenuAction::RewindUpdate));
    }

    #[test]
    fn suggestions_dim_samples_no_pane_imports() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        let _room = joined(
            &mut app,
            dir.path(),
            CollabDialect::Strudel,
            vec![],
            &[
                ("1", "samples('github:user/kit')\n$: s(\"mykick\")"),
                ("2", ""),
            ],
        );
        select(&mut app, "pane 2");
        app.reference_panel = Some(ReferencePanel::browse(&app.reference));
        app.sync_reference_compat();
        let panel = app.reference_panel.as_mut().expect("reference column");
        panel.sounds = vec![
            crate::app::tests::support::bank("mykick", "github:user/kit"),
            crate::app::tests::support::bank("mysnare", "github:user/other"),
        ];
        assert!(!panel.sound_local_only(&panel.sounds[0]), "pane 1 loads it");
        assert!(panel.sound_local_only(&panel.sounds[1]), "no pane loads it");
    }

    #[test]
    fn the_collab_panel_lists_people_with_their_pane_and_the_activity() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        let room = joined(
            &mut app,
            dir.path(),
            CollabDialect::Strudel,
            vec![],
            &[("1", "$: s(\"bd\")")],
        );
        assert!(app.collab_panel_visible());
        room.script.borrow_mut().push_back(ScriptedStep {
            peers: Some(vec![peer(10, "alice", Some("1"), None)]),
            status: None,
            event: CollabEvent::Peers,
        });
        room.push(CollabEvent::Evaluated {
            pane: "1".into(),
            user: "alice".into(),
            body: "$: s(\"bd\")".into(),
        });
        room.script.borrow_mut().push_back(ScriptedStep {
            peers: None,
            status: Some(CollabStatus::Reconnecting("dropped".into())),
            event: CollabEvent::Status(CollabStatus::Reconnecting("dropped".into())),
        });
        room.script.borrow_mut().push_back(ScriptedStep {
            peers: None,
            status: Some(CollabStatus::Connected),
            event: CollabEvent::Status(CollabStatus::Connected),
        });
        app.pump_collab();
        let text = paint_frame(&mut app, 130, 32);
        assert!(text.contains("Flok · connected"), "{text}");
        assert!(text.contains("sam (you) · pane 1"), "{text}");
        assert!(text.contains("alice · pane 1"), "{text}");
        let activity: Vec<&str> = app
            .collab
            .as_ref()
            .expect("in a session")
            .activity
            .iter()
            .map(|entry| entry.text.as_str())
            .collect();
        assert_eq!(
            activity,
            [
                "connected to Flok",
                "alice joined",
                "alice ran pane 1",
                "reconnecting…",
                "reconnected to Flok",
            ]
        );

        // View > Collab panel hides it and brings it back, focused, and
        // Esc hides it again.
        app.dispatch_menu_action(MenuAction::CollabPanel)
            .expect("collab panel");
        assert!(!app.collab_panel_visible());
        app.dispatch_menu_action(MenuAction::CollabPanel)
            .expect("collab panel");
        assert!(app.collab_panel_visible());
        let _ = paint_frame(&mut app, 130, 32);
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(!app.collab_panel_visible());
    }

    #[test]
    fn the_session_subset_refuses_rustel_only_calls_or_allows_them() {
        let rustel_only = std::sync::Arc::<str>::from(r#"loadCSound("instr 1\nendin")"#);
        for (subset, refused) in [
            (CollabDialect::Strudel, true),
            (CollabDialect::Rustel, false),
        ] {
            let dir = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(dir.path());
            let _room = joined(&mut app, dir.path(), subset, vec![], &[("1", "")]);
            assert_eq!(app.is_current_web_strudel_compat(), refused);
            let revision = app.scenes.current().editor.revision();
            assert_eq!(app.refuse_unclean(revision, &rustel_only), refused);
        }
    }

    #[test]
    fn collaboration_settings_tab_manages_zero_one_two_servers_dialects_and_persistence() {
        use crossterm::event::KeyCode;
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());

        // Default list has 1 entry: Flok / wss://flok.cc / Strudel.
        let defaults = app.prefs.collab_servers();
        assert_eq!(defaults.len(), 1);
        assert_eq!(defaults[0].display_name(), "Flok");
        assert_eq!(defaults[0].protocol, "relay");
        assert_eq!(defaults[0].server, "wss://flok.cc");
        assert_eq!(defaults[0].dialect, crate::collab::CollabDialect::Strudel);

        // Open Settings -> Collaboration tab and verify rendering: no actions box, footer hints present.
        app.toggle_settings_sheet();
        app.settings_sheet
            .as_mut()
            .expect("sheet")
            .show_page(crate::settings::SettingsPage::Collab);
        let frame = paint_frame(&mut app, 120, 32);
        assert!(frame.contains("collab"), "{frame}");
        assert!(frame.contains("display name"), "{frame}");
        assert!(frame.contains("wss://flok.cc"), "{frame}");
        assert!(frame.contains("subset: strudel"), "{frame}");
        assert!(frame.contains("a adds"), "{frame}");
        assert!(frame.contains("r resets"), "{frame}");
        assert!(!frame.contains("+ add"), "{frame}");
        assert!(!frame.contains("reset defaults"), "{frame}");

        // Move down to server 0 and toggle dialect with Space -> rustel.
        press(&mut app, KeyCode::Down, KeyModifiers::NONE);
        press(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        assert_eq!(
            app.prefs.collab_servers()[0].dialect,
            crate::collab::CollabDialect::Rustel
        );

        // Duplicate name and duplicate URL (even with trailing slash / case difference) are rejected.
        assert!(app.submit_add_collab_server_name("flok").is_err());
        app.start_add_collab_server();
        assert!(matches!(
            app.set_prompt,
            Some((SetPrompt::AddCollabServerName, _))
        ));
        app.submit_add_collab_server_name("Studio Jam")
            .expect("accept distinct name");
        assert!(matches!(
            app.set_prompt,
            Some((SetPrompt::AddCollabServerUrl, _))
        ));
        assert!(
            app.submit_add_collab_server_url("WSS://FLOK.CC/").is_err(),
            "duplicate URL must be rejected"
        );
        app.submit_add_collab_server_url("wss://jam.example.org")
            .expect("accept distinct url");
        assert!(matches!(
            app.set_prompt,
            Some((SetPrompt::AddCollabServerDialect, _))
        ));
        app.finish_add_collab_server_dialect(crate::collab::CollabDialect::Rustel)
            .expect("finish add server");
        app.close_set_prompt();
        if let Some(sheet) = app.settings_sheet.as_mut() {
            sheet.collab_server_count = app.prefs.collab_servers().len();
        }
        assert_eq!(app.prefs.collab_servers().len(), 2);
        assert_eq!(app.prefs.collab_servers()[1].display_name(), "Studio Jam");
        assert_eq!(
            app.prefs.collab_servers()[1].dialect,
            crate::collab::CollabDialect::Rustel
        );

        // Renaming rejects collision with another entry, accepts a fresh name.
        assert!(app.finish_rename_collab_server(1, "Flok").is_err());
        app.finish_rename_collab_server(1, "Rustel Jam")
            .expect("rename server");
        assert_eq!(app.prefs.collab_servers()[1].display_name(), "Rustel Jam");

        // `d` on a server row asks for confirmation first; Esc cancels without deleting.
        press(&mut app, KeyCode::Char('d'), KeyModifiers::NONE);
        assert!(matches!(
            app.set_prompt,
            Some((SetPrompt::ConfirmRemoveCollabServer(0), _))
        ));
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(app.prefs.collab_servers().len(), 2);

        // `r` asks for confirmation before resetting; Esc cancels without resetting.
        press(&mut app, KeyCode::Char('r'), KeyModifiers::NONE);
        assert!(matches!(
            app.set_prompt,
            Some((SetPrompt::ConfirmResetCollabServers, _))
        ));
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(app.prefs.collab_servers().len(), 2);

        // With 2 entries, Create / Join opens a server picker.
        app.close_settings_sheet();
        app.new_collab_session();
        assert!(matches!(
            app.set_prompt,
            Some((
                SetPrompt::PickCollabServer(super::CollabPickIntent::Host),
                _
            ))
        ));
        app.close_set_prompt();
        app.start_join_collab_session();
        assert!(matches!(
            app.set_prompt,
            Some((
                SetPrompt::PickCollabServer(super::CollabPickIntent::Join),
                _
            ))
        ));
        app.close_set_prompt();

        // Remove both entries down to 0, serialize & deserialize -> 0 entries persist!
        app.remove_collab_server(1);
        app.remove_collab_server(0);
        assert!(app.prefs.collab_servers().is_empty());
        let json = serde_json::to_string(&app.prefs).expect("serialize prefs");
        let reloaded: crate::prefs::StudioPrefs =
            serde_json::from_str(&json).expect("deserialize prefs");
        assert!(
            reloaded.collab_servers().is_empty(),
            "0 configured servers must survive persistence"
        );

        // Confirmed reset via Settings > `r` -> Enter restores default Flok.
        app.toggle_settings_sheet();
        app.settings_sheet
            .as_mut()
            .expect("sheet")
            .show_page(crate::settings::SettingsPage::Collab);
        press(&mut app, KeyCode::Char('r'), KeyModifiers::NONE);
        assert!(matches!(
            app.set_prompt,
            Some((SetPrompt::ConfirmResetCollabServers, _))
        ));
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let restored = app.prefs.collab_servers();
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].display_name(), "Flok");
        assert_eq!(restored[0].server, "wss://flok.cc");
        assert_eq!(restored[0].dialect, crate::collab::CollabDialect::Strudel);
    }

    #[test]
    fn top_right_dialect_flips_between_strudel_and_rustel_and_keeps_register_as_strudel() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());

        // 1. Pure web-Strudel score shows `· strudel`.
        set_current_text(&mut app, r#"$: note("c3 e3 g3").s("sawtooth").lpf(1200)"#);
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
        set_current_text(
            &mut app,
            "register('warm', (x, pat) => pat.lpf(x))\n$: note(\"c3\").s(\"sawtooth\").warm(800)",
        );
        assert!(!app.current_scene_uses_rustel_dialect());

        // 3. Score calling a Rustel-only feature (`loadCSound` / `vsti` / `limit`) flips to `· rustel`.
        set_current_text(&mut app, r#"$: note("c3 e3").vsti("Surge XT")"#);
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

    #[test]
    fn a_peer_block_plays_at_its_place_in_the_score() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        let text = "$: s(\"bd\")\n\n  $: s(\"hh\").gain(slider(0.5, 0, 1))  \n";
        let room = joined(
            &mut app,
            dir.path(),
            CollabDialect::Rustel,
            vec![],
            &[("1", text)],
        );
        let block = "  $: s(\"hh\").gain(slider(0.5, 0, 1))\n";
        room.push(CollabEvent::Evaluated {
            pane: "1".into(),
            user: "peer".into(),
            body: block.into(),
        });
        app.pump_collab();

        let sent = app
            .pending_evaluation
            .iter()
            .chain(app.inflight.values())
            .next()
            .expect("the block plays");
        assert_eq!(sent.source.trim(), block.trim());
        assert_eq!(sent.source.find("slider"), text.find("slider"));
    }

    #[test]
    fn remote_subset_update_cannot_widen_strudel_room_to_rustel() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut app = app_over(dir.path());
        let room = joined(
            &mut app,
            dir.path(),
            CollabDialect::Strudel,
            vec![],
            &[("1", "$: s(\"bd\")")],
        );
        assert!(app.current_scene_capabilities().web_strudel_subset);
        room.push(CollabEvent::Subset(CollabDialect::Rustel));
        app.pump_collab();
        assert!(
            app.current_scene_capabilities().web_strudel_subset,
            "remote write must not widen Strudel room to Rustel after join"
        );
    }

    #[test]
    fn samples_tab_dims_tags_sorts_last_and_refuses_local_only_sounds_in_rooms() {
        use crate::reference::{PanelAction, Reference, ReferencePanel, ReferenceView, Tab};
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;
        use ratatui::style::Modifier;
        use ratatui::widgets::Widget;
        use rustel_runtime::samples::{SoundCategory, SoundEntry, SoundOrigin};

        let reference = Reference::load(|_| true);
        let theme = crate::theme::Theme::built_in_default();
        let mut panel = ReferencePanel::browse(&reference);
        panel.tab = Tab::Samples;
        panel.sounds = vec![
            SoundEntry {
                name: "mykick".into(),
                variants: 1,
                variant_names: Vec::new(),
                origin: SoundOrigin::Global,
                category: SoundCategory::Mine,
                location: None,
                import: Some("github:user/kit".into()),
            },
            SoundEntry {
                name: "bd".into(),
                variants: 4,
                variant_names: Vec::new(),
                origin: SoundOrigin::Default,
                category: SoundCategory::Drums,
                location: None,
                import: None,
            },
        ];

        // In a room with no score imports: `mykick` is local-only and cannot be inserted.
        panel.set_room(Some(Vec::new()));
        assert!(panel.sound_local_only(&panel.sounds[0]));
        assert!(!panel.sound_local_only(&panel.sounds[1]));

        // Search puts `bd` or room-playable sounds before local-only ones, renders `[local only]`
        // with DIM + CROSSED_OUT, and refuses Enter insert on `mykick`.
        panel.sound_query = "mykick".into();
        panel.refresh_sounds();
        let area = Rect::new(0, 0, 80, 18);
        let mut buf = Buffer::empty(area);
        ReferenceView::test_default(&reference, &panel, &theme).render(area, &mut buf);
        let rendered = buffer_text(&buf);
        assert!(
            rendered.contains("[local only]"),
            "expected [local only] tag in Samples tab:\n{rendered}"
        );
        let mut found_crossed = false;
        for y in 3..area.height {
            let row: String = (0..area.width)
                .map(|x| buf.cell((x, y)).expect("cell").symbol())
                .collect();
            if row.contains("[local only]")
                && let Some(col) = row.find("mykick")
            {
                let cell = buf.cell((col as u16, y)).expect("cell");
                assert!(cell.modifier.contains(Modifier::CROSSED_OUT));
                found_crossed = true;
                break;
            }
        }
        assert!(found_crossed, "mykick row not found:\n{rendered}");
        assert_eq!(panel.confirm(&reference), PanelAction::Nothing);

        // Once the room score explicitly imports `github:user/kit`, `mykick` unlocks!
        let imports = rustel_runtime::sounds::samples_imports("samples('github:user/kit')");
        panel.set_room(Some(imports));
        assert!(!panel.sound_local_only(&panel.sounds[0]));
        assert_eq!(
            panel.confirm(&reference),
            PanelAction::Copy("mykick".into())
        );
    }

    #[test]
    fn open_pane_in_collab_adds_a_session_pane_instead_of_an_orphaned_local_scene() {
        let dir = tempfile::tempdir().expect("dir");
        let mut app = app_over(dir.path());
        let _room = joined(
            &mut app,
            dir.path(),
            CollabDialect::Strudel,
            vec![],
            &[("1", "s('bd')")],
        );
        app.open_pane();
        app.pump_collab();
        assert_eq!(scene_names(&app), vec!["pane 1", "pane 2"]);
        assert_eq!(app.panes.len(), 2);
        let view = app.collab.as_ref().expect("still in collab");
        assert_eq!(view.panes.len(), 2);

        // Unlike New scene, Add pane does not stop at the empty second pane.
        app.open_pane();
        app.pump_collab();
        assert_eq!(app.panes.len(), 3);
        assert_eq!(app.scenes.current().name(), "pane 3");
    }

    #[test]
    fn strudel_server_entry_cannot_be_widened_to_rustel_on_join() {
        let dir = tempfile::tempdir().expect("dir");
        let mut app = app_over(dir.path());
        app.prefs.sets_directory = Some(dir.path().join("sets").display().to_string());
        let left = Rc::new(Cell::new(false));
        let script: Script = Rc::default();
        let published: Published = Rc::default();
        let mut server = crate::prefs::default_collab_server();
        server.dialect = CollabDialect::Strudel;
        app.attach_collab(
            Box::new(ScriptedRoom {
                left: Rc::clone(&left),
                status: CollabStatus::Connected,
                subset: CollabDialect::Rustel,
                peers: vec![],
                script: Rc::clone(&script),
                published: Rc::clone(&published),
                panes: Vec::new(),
                pending: Vec::new(),
            }),
            crate::collab::protocol("relay"),
            &server,
            false,
        );
        script
            .borrow_mut()
            .push_back(ScriptedStep::event(CollabEvent::Joined { focus: None }));
        script.borrow_mut().push_back(ScriptedStep::event(pane(
            "1",
            Some(Language::Strudel),
            "s('bd')",
        )));
        app.pump_collab();
        let id = app.scenes.current().id;
        assert!(app.scene_capabilities(id).web_strudel_subset);
    }

    #[test]
    fn retargeting_to_non_playable_clears_heard_and_removing_last_pane_leaves_cleanly() {
        let dir = tempfile::tempdir().expect("dir");
        let mut app = app_over(dir.path());
        let room = joined(
            &mut app,
            dir.path(),
            CollabDialect::Strudel,
            vec![],
            &[("1", "s('bd')")],
        );
        room.push(CollabEvent::Evaluated {
            pane: "1".into(),
            user: "alex".into(),
            body: "s('hh')".into(),
        });
        room.push(CollabEvent::PaneRetargeted {
            pane: "1".into(),
            kind: "hydra".into(),
            language: None,
        });
        app.pump_collab();
        let view = app.collab.as_ref().expect("still in collab");
        assert!(view.panes[0].heard.is_none());
        assert!(view.panes[0].language.is_none());
        room.push(CollabEvent::PaneRemoved { pane: "1".into() });
        app.pump_collab();
        assert!(
            app.collab.is_none(),
            "removing the last pane leaves cleanly"
        );
        assert!(room.left.get());
    }

    #[test]
    fn whole_line_slice_refuses_lines_inside_a_block_comment() {
        let text = "/*\ns('bd')\n*/\ns('hh')\n";
        assert_eq!(super::whole_line_slice(text, "s('bd')"), None);
        assert!(super::whole_line_slice(text, "s('hh')").is_some());
    }
}
