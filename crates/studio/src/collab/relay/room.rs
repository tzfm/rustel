//! A relay session as Studio sees it: the shared document with every pane,
//! the people in it, and the evaluations they send.
//!
//! The room lives on the interface thread beside the editors, so each
//! editor's text and its pane's shared text change in the same order. The
//! network thread only carries frames to and from it.

use std::collections::HashSet;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::collab::{ByteEdit, CollabDialect, Peer};
use yrs::sync::{Awareness, DefaultProtocol, Message, Protocol, SyncMessage};
use yrs::types::Delta;
use yrs::types::text::TextEvent;
use yrs::undo::Options as UndoOptions;
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;
use yrs::{
    Assoc, ClientID, Doc, GetString, IndexedSequence, Map, MapRef, Observable, OffsetKind, Options,
    Origin, ReadTxn, StickyIndex, Text, TextRef, Transact, UndoManager,
};

/// The Flok web client's palette: each person's caret colour, and the light
/// one their selection takes.
pub const PALETTE: [&str; 8] = [
    "#30bced", "#6eeb83", "#ffbc42", "#ecd444", "#ee6352", "#9ac2c9", "#8acb88", "#1be7ff",
];

/// The origin of text this Studio typed. The change observers skip it,
/// because the editor already holds that text.
const LOCAL: &str = "rustel";

/// Presence is renewed this often: a browser forgets a person it has not
/// heard from for 30 s.
const RENEW_EVERY: Duration = Duration::from_secs(15);

/// Typing within this many milliseconds undoes as one step, as in the web
/// client.
const UNDO_CAPTURE_MS: u64 = 500;

/// The document map that holds each pane's relay target, by pane id.
const TARGETS: &str = "targets";

/// The document map that holds each pane's subset, by pane id. The Strudel
/// web page reads only its own maps, so it never sees this one.
const SUBSETS: &str = "subsets";

/// An evaluation someone sent, or this Studio sends, for one pane.
#[derive(Clone, Debug, PartialEq, serde::Serialize, Deserialize)]
pub struct EvalMessage {
    #[serde(rename = "docId")]
    pub doc_id: String,
    pub body: String,
    pub user: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub from: Option<u32>,
    #[serde(default)]
    pub to: Option<u32>,
}

/// What a host writes into a session that has no pane yet.
#[derive(Clone, Copy, Debug)]
pub struct Start {
    /// The relay target of the first pane.
    pub target: &'static str,
    pub subset: CollabDialect,
}

/// A change to the session's list of panes.
#[derive(Clone, Debug, PartialEq)]
pub enum PaneChange {
    /// A pane appeared, with its relay target and whole text.
    Added {
        id: String,
        target: String,
        text: String,
    },
    /// A pane's relay target changed.
    Retargeted {
        id: String,
        target: String,
    },
    Removed {
        id: String,
    },
}

/// What a frame from the server changed.
#[derive(Debug, Default)]
pub struct Received {
    /// Frames owed back to the server.
    pub replies: Vec<Vec<u8>>,
    /// Panes that appeared, changed target or went.
    pub panes: Vec<PaneChange>,
    /// Text other people typed, by pane, for the editors.
    pub edits: Vec<(String, Vec<ByteEdit>)>,
    /// Who is here or where their caret is changed.
    pub peers_changed: bool,
    /// The document arrived with this frame. The panes it holds are in
    /// `panes`.
    pub joined: bool,
    /// A change to the session's subset after join.
    pub subset: Option<CollabDialect>,
    /// Why this session cannot go on: the document broke a safety limit.
    pub refused: Option<&'static str>,
}

/// The document holds more text than the editor takes.
const OVERSIZED: &str = "the session's text exceeds the editor size limit";

/// A pane holds an object among its text, which no text editor writes. The
/// document counts it as one unit, so no position after it would match.
const NOT_TEXT: &str = "a pane of the session holds something that is not text";

/// The server named more people than any session holds.
const CROWDED: &str = "the session names too many people";

impl Received {
    fn refused(reason: &'static str) -> Self {
        Self {
            refused: Some(reason),
            ..Self::default()
        }
    }
}

/// The result of matching local panes to the document's `targets` map.
#[derive(Debug, Default)]
pub struct PaneSync {
    pub changes: Vec<PaneChange>,
    /// Presence frame owed to peers when the removed pane held the local caret.
    pub presence: Option<Vec<u8>>,
    /// Set when `targets` or a pane's text broke a safety limit.
    pub refused: Option<&'static str>,
}

impl PaneSync {
    fn refused(reason: &'static str) -> Self {
        Self {
            refused: Some(reason),
            ..Self::default()
        }
    }
}

/// One pane: its shared text, the editor's copy of it, and this Studio's
/// own undo history in it.
struct Pane {
    id: String,
    target: String,
    text: TextRef,
    /// The pane text as the editor holds it.
    mirror: String,
    undo: UndoManager,
    /// One entry per remote transaction: its walk over the text.
    changes: Receiver<Vec<Change>>,
}

pub struct Room {
    awareness: Awareness,
    /// What this Studio writes into an empty session, when it hosts one.
    start: Option<Start>,
    /// Upper bound on the subset this room may ever use.
    max_dialect: CollabDialect,
    /// Subset latched once synced and the first pane has arrived.
    latched_dialect: Option<CollabDialect>,
    /// Whether the server's document has arrived.
    synced: bool,
    /// In pane order.
    panes: Vec<Pane>,
    name: String,
    colour: &'static str,
    /// The pane this Studio's caret is in, and the caret in UTF-16 units.
    caret: Option<(String, u32, u32)>,
    renewed: Instant,
    renewals: u64,
    peers: Vec<Peer>,
    /// People from before a drop whom the server has not named again. Their
    /// state stays, because removing it raises its clock, and the state the
    /// server sends again would then read as old.
    absent: HashSet<ClientID>,
    sync_bytes_since_check: usize,
}

/// A remote change in UTF-16 units, as Yjs counts them.
enum Change {
    Retain(u32),
    Insert(String),
    Delete(u32),
}

#[derive(Deserialize)]
struct PeerState {
    user: Option<PeerUser>,
    /// Read on its own, so a caret this client cannot place still leaves
    /// the person in the list.
    cursor: Option<serde_json::Value>,
    #[serde(rename = "hiddenCaret", default)]
    hidden_caret: bool,
}

#[derive(Deserialize)]
struct PeerUser {
    name: Option<String>,
    color: Option<String>,
    /// Set by Studio, which moves off a colour someone else has. A browser
    /// never does.
    #[serde(default)]
    rustel: bool,
}

#[derive(Deserialize)]
struct PeerCursor {
    anchor: StickyIndex,
    head: StickyIndex,
}

impl Room {
    pub fn new(name: String, start: Option<Start>, max_dialect: CollabDialect) -> Self {
        let max_dialect = match start {
            Some(start) => start.subset.clamp(max_dialect),
            None => max_dialect,
        };
        let start = start.map(|start| Start {
            target: start.target,
            subset: start.subset.clamp(max_dialect),
        });
        let doc = Doc::with_options(Options {
            offset_kind: OffsetKind::Utf16,
            ..Options::default()
        });
        let colour = PALETTE[(doc.client_id().get() % PALETTE.len() as u64) as usize];
        let mut room = Self {
            awareness: Awareness::new(doc),
            start,
            max_dialect,
            latched_dialect: None,
            synced: false,
            panes: Vec::new(),
            name,
            colour,
            caret: None,
            renewed: Instant::now(),
            renewals: 0,
            peers: Vec::new(),
            absent: HashSet::new(),
            sync_bytes_since_check: 0,
        };
        room.publish_presence();
        room
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn colour(&self) -> &'static str {
        self.colour
    }

    /// Whether the server's document has arrived.
    pub fn is_joined(&self) -> bool {
        self.synced
    }

    /// The panes in order, each with its relay target.
    pub fn panes(&self) -> impl Iterator<Item = (&str, &str)> {
        self.panes
            .iter()
            .map(|pane| (pane.id.as_str(), pane.target.as_str()))
    }

    /// Pane `id`'s text as the editor should hold it.
    pub fn text(&self, id: &str) -> Option<&str> {
        Some(self.pane(id)?.mirror.as_str())
    }

    /// The first pane's subset as written in the document's `subsets` map.
    fn first_pane_subset(&self) -> Option<CollabDialect> {
        let first = self.panes.first()?;
        let txn = self.awareness.doc().transact();
        let subsets = txn.get_map(SUBSETS)?;
        let subset = subsets.get(&txn, &first.id)?;
        CollabDialect::from_label(&subset.to_string(&txn))
    }

    /// Latch the resolved subset once synced with at least one pane, allowing
    /// narrowing to `Strudel` but never widening `Strudel` to `Rustel`.
    fn latch_dialect(&mut self) {
        if !self.synced || self.panes.is_empty() {
            return;
        }
        let current = self
            .first_pane_subset()
            .unwrap_or_default()
            .clamp(self.max_dialect);
        self.latched_dialect = Some(match self.latched_dialect {
            Some(previous) => current.clamp(previous),
            None => current,
        });
    }

    /// The session's subset: read from the first pane, capped by `max_dialect`,
    /// and never widened past a latched `Strudel` subset.
    pub fn subset(&self) -> Option<CollabDialect> {
        if self.max_dialect == CollabDialect::Strudel {
            return Some(CollabDialect::Strudel);
        }
        if let Some(latched) = self.latched_dialect {
            if self.panes.is_empty() {
                return Some(latched);
            }
            let current = self
                .first_pane_subset()
                .unwrap_or_default()
                .clamp(self.max_dialect);
            return Some(current.clamp(latched));
        }
        self.first_pane_subset()
            .map(|dialect| dialect.clamp(self.max_dialect))
    }

    pub fn peers(&self) -> &[Peer] {
        &self.peers
    }

    fn pane(&self, id: &str) -> Option<&Pane> {
        self.panes.iter().find(|pane| pane.id == id)
    }

    fn pane_mut(&mut self, id: &str) -> Option<&mut Pane> {
        self.panes.iter_mut().find(|pane| pane.id == id)
    }

    /// The frames a fresh connection starts with: what this document has,
    /// and who this is. Only this Studio's own presence goes out: the
    /// others' is the server's to send, and a copy kept from before a drop
    /// would bring back people who left meanwhile. It goes out as a new
    /// state: a server that saw the last connection close ignores the old one.
    pub fn opening(&mut self) -> Vec<Vec<u8>> {
        self.publish_presence();
        let state = self.awareness.doc().transact().state_vector();
        let mut frames = vec![Message::Sync(SyncMessage::SyncStep1(state)).encode_v1()];
        frames.extend(self.presence_frame());
        frames
    }

    /// Replace missed deltas with the whole document and the current local presence.
    pub fn resync(&mut self) -> Vec<Vec<u8>> {
        let update = self
            .awareness
            .doc()
            .transact()
            .encode_state_as_update_v1(&yrs::StateVector::default());
        let mut frames = vec![Message::Sync(SyncMessage::Update(update)).encode_v1()];
        // A reconnect's opening request can still be in the queue we replace.
        frames.extend(self.opening());
        frames
    }

    /// The connection dropped: the people in the room are unknown until
    /// the server says again.
    pub fn forget_peers(&mut self) -> bool {
        let local = self.awareness.client_id();
        self.absent = self
            .awareness
            .iter()
            .map(|(client, _)| client)
            .filter(|client| *client != local)
            .collect();
        self.refresh_peers()
    }

    /// Take one frame from the server.
    pub fn receive(&mut self, frame: &[u8]) -> Received {
        let mut received = Received::default();
        if frame.len() > MAX_ROOM_FRAME_BYTES {
            return Received::refused(OVERSIZED);
        }
        let Ok(message) = Message::decode_v1(frame) else {
            return received;
        };
        let first_sync =
            !self.synced && matches!(message, Message::Sync(SyncMessage::SyncStep2(_)));
        let previous_subset = (self.synced
            && matches!(
                message,
                Message::Sync(SyncMessage::SyncStep2(_) | SyncMessage::Update(_))
            ))
        .then(|| self.subset().unwrap_or_default());
        let presence = matches!(message, Message::Awareness(_));
        if presence && frame.len() > MAX_AWARENESS_BYTES {
            return received;
        }
        if let Message::Awareness(update) = &message {
            self.absent
                .retain(|client| !update.clients.contains_key(client));
        }
        let handled = match DefaultProtocol.handle_message(&mut self.awareness, message) {
            Ok(Some(reply)) => {
                received.replies.push(reply.encode_v1());
                true
            }
            Ok(None) => true,
            Err(_) => false,
        };
        if !handled {
            return received;
        }
        if presence {
            self.trim_awareness();
            // A removed state keeps its entry, so only this bounds the table.
            if self.awareness.iter().count() > MAX_AWARENESS_ENTRIES {
                return Received::refused(CROWDED);
            }
        } else {
            self.sync_bytes_since_check = self.sync_bytes_since_check.saturating_add(frame.len());
            if self.sync_bytes_since_check >= MAX_ROOM_DOC_BYTES {
                self.sync_bytes_since_check = 0;
                let encoded = self
                    .awareness
                    .doc()
                    .transact()
                    .encode_state_as_update_v1(&yrs::StateVector::default());
                if encoded.len() > MAX_ROOM_DOC_BYTES {
                    return Received::refused(OVERSIZED);
                }
            }
        }
        // Text first: an edit to a pane that goes in this frame still
        // reaches its editor before the pane is gone.
        received.edits = self.drain_changes();
        if total_pane_bytes(&self.panes) > MAX_ROOM_DOC_BYTES {
            return Received::refused(OVERSIZED);
        }
        if !self.mirrors_match(&received.edits) {
            return Received::refused(NOT_TEXT);
        }
        if first_sync {
            self.synced = true;
            received.joined = true;
            received.replies.extend(self.start_if_empty());
        }
        let synced = self.sync_panes();
        let oversized = (total_pane_bytes(&self.panes) > MAX_ROOM_DOC_BYTES).then_some(OVERSIZED);
        if let Some(reason) = synced.refused.or(oversized) {
            if first_sync {
                self.synced = false;
            }
            return Received::refused(reason);
        }
        received.panes = synced.changes;
        received.replies.extend(synced.presence);
        self.latch_dialect();
        if let Some(previous) = previous_subset {
            let subset = self.subset().unwrap_or_default();
            received.subset = (subset != previous).then_some(subset);
        }
        if presence || !received.edits.is_empty() || !received.panes.is_empty() {
            received.peers_changed = self.refresh_peers();
        }
        if presence && let Some(frame) = self.settle_colour() {
            received.replies.push(frame);
            received.peers_changed = true;
        }
        received
    }

    /// A host's first pane, written when the session it joined has none.
    fn start_if_empty(&mut self) -> Option<Vec<u8>> {
        let start = self.start?;
        let doc = self.awareness.doc();
        let targets: MapRef = doc.get_or_insert_map(TARGETS);
        if targets.len(&doc.transact()) > 0 {
            return None;
        }
        self.write_pane(
            "1",
            start.target,
            Some(start.subset.clamp(self.max_dialect)),
        )
    }

    /// Write pane `id` into the document's maps. Returns the update frame.
    fn write_pane(&self, id: &str, target: &str, subset: Option<CollabDialect>) -> Option<Vec<u8>> {
        let doc = self.awareness.doc();
        let targets: MapRef = doc.get_or_insert_map(TARGETS);
        let subsets: MapRef = doc.get_or_insert_map(SUBSETS);
        let mut txn = doc.transact_mut_with(LOCAL);
        if let Some(subset) = subset {
            subsets.insert(&mut txn, id, subset.label());
        }
        targets.insert(&mut txn, id, target);
        let update = txn.encode_update_v1();
        drop(txn);
        Some(Message::Sync(SyncMessage::Update(update)).encode_v1())
    }

    /// Add a pane of `target` after the last one, numbered as the web
    /// client numbers them. Returns its id and the update frame. The pane
    /// itself arrives through [`Room::sync_panes`].
    pub fn add_pane(
        &mut self,
        target: &str,
        subset: Option<CollabDialect>,
    ) -> Option<(String, Vec<u8>)> {
        // After the highest number in use, so an id never names a pane
        // that is still there.
        let highest = self
            .panes
            .iter()
            .filter_map(|pane| pane.id.parse::<u32>().ok())
            .max()
            .unwrap_or(0);
        let id = match highest.checked_add(1) {
            Some(next) => next.to_string(),
            None => (1..=u32::MAX)
                .map(|number| number.to_string())
                .find(|id| self.pane(id).is_none())?,
        };
        let subset = subset.map(|dialect| {
            let capped = dialect.clamp(self.max_dialect);
            match self.latched_dialect {
                Some(latched) => capped.clamp(latched),
                None => capped,
            }
        });
        let frame = self.write_pane(&id, target, subset)?;
        Some((id, frame))
    }

    /// Whether pane `id` can go. The web client numbers panes 1 to N and
    /// removes only the last, so a relay session removes only its last
    /// pane too.
    pub fn removable(&self, id: &str) -> Result<(), &'static str> {
        let last = self.panes.last().ok_or("the session has no pane")?;
        if last.id != id {
            return Err("this server removes only the last pane");
        }
        Ok(())
    }

    /// Remove pane `id` and its text, as [`Room::removable`] allows.
    /// Returns the update frame.
    pub fn remove_pane(&mut self, id: &str) -> Result<Vec<u8>, &'static str> {
        self.removable(id)?;
        let last = self.panes.last().ok_or("the session has no pane")?;
        let doc = self.awareness.doc();
        let targets: MapRef = doc.get_or_insert_map(TARGETS);
        let subsets: MapRef = doc.get_or_insert_map(SUBSETS);
        let mut txn = doc.transact_mut_with(LOCAL);
        let length = last.text.len(&txn);
        if length > 0 {
            last.text.remove_range(&mut txn, 0, length);
        }
        targets.remove(&mut txn, id);
        subsets.remove(&mut txn, id);
        let update = txn.encode_update_v1();
        drop(txn);
        Ok(Message::Sync(SyncMessage::Update(update)).encode_v1())
    }

    /// Match the panes to the document's `targets` map: open the ones it
    /// added, retarget the ones it changed, drop the ones it removed.
    pub fn sync_panes(&mut self) -> PaneSync {
        let doc = self.awareness.doc().clone();
        let targets: MapRef = doc.get_or_insert_map(TARGETS);
        let (wanted, precheck_oversized) = {
            let txn = doc.transact();
            if targets.len(&txn) as usize > MAX_TARGETS_ENTRIES {
                return PaneSync::refused(OVERSIZED);
            }
            let mut entries = targets
                .iter(&txn)
                .filter(|(id, _)| valid_pane_id(id))
                .map(|(id, target)| (id.to_owned(), sanitize_target(&target.to_string(&txn))))
                .collect::<Vec<_>>();
            entries.sort_by(|a, b| pane_order(&a.0, &b.0));
            let mut deduped: Vec<(String, String)> =
                Vec::with_capacity(entries.len().min(MAX_PANES));
            for entry in entries {
                if deduped
                    .iter()
                    .any(|(kept, _)| kept.eq_ignore_ascii_case(&entry.0))
                {
                    continue;
                }
                deduped.push(entry);
                if deduped.len() >= MAX_PANES {
                    break;
                }
            }
            let unchanged = self.panes.len() == deduped.len()
                && self
                    .panes
                    .iter()
                    .zip(&deduped)
                    .all(|(pane, (id, target))| pane.id == *id && pane.target == *target);
            if unchanged {
                return PaneSync::default();
            }
            // Pre-check UTF-16 lengths against the room budget before opening
            // panes: every UTF-16 code unit takes at least one UTF-8 byte.
            let mut min_bytes = self
                .panes
                .iter()
                .filter(|pane| deduped.iter().any(|(id, _)| *id == pane.id))
                .map(|pane| pane.mirror.len())
                .fold(0usize, usize::saturating_add);
            let mut over = min_bytes > MAX_ROOM_DOC_BYTES;
            if !over {
                for (id, _) in &deduped {
                    if self.pane(id).is_none()
                        && let Some(text) = txn.get_text(format!("text:{id}"))
                    {
                        min_bytes = min_bytes.saturating_add(text.len(&txn) as usize);
                        if min_bytes > MAX_ROOM_DOC_BYTES {
                            over = true;
                            break;
                        }
                    }
                }
            }
            (deduped, over)
        };
        if precheck_oversized {
            return PaneSync::refused(OVERSIZED);
        }
        let mut changes = Vec::new();
        self.panes.retain(|pane| {
            let kept = wanted.iter().any(|(id, _)| *id == pane.id);
            if !kept {
                pane.text.unobserve(LOCAL);
                changes.push(PaneChange::Removed {
                    id: pane.id.clone(),
                });
            }
            kept
        });
        let mut total_bytes = total_pane_bytes(&self.panes);
        for (id, target) in &wanted {
            match self.pane_mut(id) {
                Some(pane) if pane.target != *target => {
                    pane.target.clone_from(target);
                    changes.push(PaneChange::Retargeted {
                        id: id.clone(),
                        target: target.clone(),
                    });
                }
                Some(_) => {}
                None => {
                    let budget = MAX_ROOM_DOC_BYTES.saturating_sub(total_bytes);
                    let pane = match open_pane(&doc, id, target, budget) {
                        Ok(pane) => pane,
                        Err(reason) => return PaneSync::refused(reason),
                    };
                    total_bytes = total_bytes.saturating_add(pane.mirror.len());
                    changes.push(PaneChange::Added {
                        id: id.clone(),
                        target: target.clone(),
                        text: pane.mirror.clone(),
                    });
                    self.panes.push(pane);
                }
            }
        }
        self.panes.sort_by(|a, b| pane_order(&a.id, &b.id));
        let mut presence = None;
        if let Some((id, _, _)) = &self.caret
            && self.pane(id).is_none()
        {
            self.caret = None;
            self.publish_presence();
            presence = self.presence_frame();
        }
        PaneSync {
            changes,
            presence,
            refused: None,
        }
    }

    fn trim_awareness(&mut self) {
        let local = self.awareness.client_id();
        let mut oversized = Vec::new();
        let mut others = Vec::new();
        for (client, state) in self.awareness.iter() {
            if client == local {
                continue;
            }
            let Some(data) = state.data.as_deref() else {
                continue;
            };
            if data.len() > MAX_AWARENESS_CLIENT_BYTES {
                oversized.push(client);
            } else {
                others.push(client);
            }
        }
        for client in oversized {
            self.awareness.remove_state(client);
        }
        if others.len() <= MAX_AWARENESS_CLIENTS {
            return;
        }
        others.sort_by_key(|client| client.get());
        for client in others.into_iter().skip(MAX_AWARENESS_CLIENTS) {
            self.awareness.remove_state(client);
        }
    }

    /// Two people in one colour look like one. Studio moves off a colour
    /// someone else has: always for a browser, which never moves, and for
    /// another Studio only when that one has the lower client id, so the
    /// two never chase each other. Returns the presence frame after a move.
    fn settle_colour(&mut self) -> Option<Vec<u8>> {
        let local = self.awareness.client_id().get();
        let others = self
            .awareness
            .iter()
            .filter(|(client, _)| client.get() != local && !self.absent.contains(client))
            .filter_map(|(client, state)| {
                let state: PeerState = serde_json::from_str(state.data.as_deref()?).ok()?;
                let user = state.user?;
                Some((client.get(), user.color?, user.rustel))
            })
            .collect::<Vec<_>>();
        let clash = others.iter().any(|(client, colour, studio)| {
            colour.eq_ignore_ascii_case(self.colour) && (!studio || *client < local)
        });
        if !clash {
            return None;
        }
        self.colour = PALETTE.into_iter().find(|free| {
            !others
                .iter()
                .any(|(_, colour, _)| colour.eq_ignore_ascii_case(free))
        })?;
        self.publish_presence();
        self.presence_frame()
    }

    /// Bring pane `id`'s shared text up to its editor's. Returns the update
    /// frame.
    pub fn local_text(&mut self, id: &str, text: &str) -> Option<Vec<u8>> {
        let doc = self.awareness.doc().clone();
        let pane = self.pane_mut(id)?;
        let diff = crate::collab::diff::minimal_diff(&pane.mirror, text)?;
        let mut txn = doc.transact_mut_with(LOCAL);
        if diff.delete_utf16 > 0 {
            pane.text
                .remove_range(&mut txn, diff.start_utf16, diff.delete_utf16);
        }
        if !diff.insert.is_empty() {
            pane.text.insert(&mut txn, diff.start_utf16, diff.insert);
        }
        let update = txn.encode_update_v1();
        drop(txn);
        pane.mirror.replace_range(
            diff.start_byte..diff.start_byte + diff.delete_bytes,
            diff.insert,
        );
        // Text typed before someone's caret moves it.
        self.refresh_peers();
        Some(Message::Sync(SyncMessage::Update(update)).encode_v1())
    }

    /// Undo this Studio's last edit in pane `id`, and only its own. The
    /// text change comes back as edits, the way a remote one does.
    pub fn undo(&mut self, id: &str) -> Option<(Vec<ByteEdit>, Vec<u8>)> {
        self.replay(id, |undo| undo.undo_blocking())
    }

    pub fn redo(&mut self, id: &str) -> Option<(Vec<ByteEdit>, Vec<u8>)> {
        self.replay(id, |undo| undo.redo_blocking())
    }

    fn replay(
        &mut self,
        id: &str,
        step: impl FnOnce(&mut UndoManager) -> bool,
    ) -> Option<(Vec<ByteEdit>, Vec<u8>)> {
        let before = self.awareness.doc().transact().state_vector();
        if !step(&mut self.pane_mut(id)?.undo) {
            return Some((Vec::new(), Vec::new()));
        }
        let update = self.awareness.doc().transact().encode_diff_v1(&before);
        let edits = self
            .drain_changes()
            .into_iter()
            .filter(|(pane, _)| pane == id)
            .flat_map(|(_, edits)| edits)
            .collect();
        self.refresh_peers();
        Some((
            edits,
            Message::Sync(SyncMessage::Update(update)).encode_v1(),
        ))
    }

    /// Say where this Studio's caret is: pane `id`, in editor bytes.
    /// Returns the presence frame when it moved.
    pub fn local_caret(&mut self, id: &str, anchor: usize, head: usize) -> Option<Vec<u8>> {
        let mirror = &self.pane(id)?.mirror;
        let caret = (utf16_at(mirror, anchor), utf16_at(mirror, head));
        if self
            .caret
            .as_ref()
            .is_some_and(|(pane, a, h)| pane == id && (*a, *h) == caret)
        {
            return None;
        }
        self.caret = Some((id.to_owned(), caret.0, caret.1));
        self.publish_presence();
        self.presence_frame()
    }

    /// Renew this Studio's presence before the browsers forget it.
    ///
    /// A relay server passes presence on only when it changes, so the
    /// renewal carries a count that does. People who go quiet are not
    /// timed out here for the same reason: their renewals never arrive,
    /// and the server says when they leave.
    pub fn tick(&mut self, now: Instant) -> Option<Vec<u8>> {
        if now.duration_since(self.renewed) < RENEW_EVERY {
            return None;
        }
        self.renewed = now;
        self.renewals = self.renewals.wrapping_add(1);
        self.publish_presence();
        self.presence_frame()
    }

    /// The frame that tells the room this Studio left.
    pub fn leaving(&mut self) -> Option<Vec<u8>> {
        let local = self.awareness.client_id();
        self.awareness.remove_state(local);
        let update = self.awareness.update_with_clients([local]).ok()?;
        Some(Message::Awareness(update).encode_v1())
    }

    /// The evaluation message for text this Studio plays in pane `id`, in
    /// the web client's shape.
    pub fn evaluation(&self, id: &str, body: &str) -> Option<EvalMessage> {
        self.pane(id)?;
        Some(EvalMessage {
            doc_id: id.to_owned(),
            body: body.to_owned(),
            user: self.name.clone(),
            mode: "web".into(),
            from: Some(0),
            to: Some(body.encode_utf16().count() as u32),
        })
    }

    fn publish_presence(&mut self) {
        let mut state = serde_json::json!({
            "user": {
                "name": self.name,
                "color": self.colour,
                "colorLight": format!("{}33", self.colour),
                "rustel": true,
            },
            "hiddenCaret": false,
            "renewal": self.renewals,
        });
        if let Some((id, anchor, head)) = &self.caret
            && let Some(pane) = self.pane(id)
        {
            let txn = self.awareness.doc().transact();
            let index = |at: u32| {
                let sticky = pane.text.sticky_index(&txn, at, Assoc::After)?;
                Some(web_position(&sticky, id))
            };
            if let (Some(anchor), Some(head)) = (index(*anchor), index(*head)) {
                state["cursor"] = serde_json::json!({ "anchor": anchor, "head": head });
            }
        }
        let _ = self.awareness.set_local_state(state);
    }

    fn presence_frame(&self) -> Option<Vec<u8>> {
        let update = self
            .awareness
            .update_with_clients([self.awareness.client_id()])
            .ok()?;
        Some(Message::Awareness(update).encode_v1())
    }

    /// Turn the observed changes into editor edits, by pane, keeping each
    /// mirror in step.
    fn drain_changes(&mut self) -> Vec<(String, Vec<ByteEdit>)> {
        let mut all = Vec::new();
        for pane in &mut self.panes {
            let mut edits = Vec::new();
            // Each walk starts at the beginning of the text as the
            // transaction before it left it.
            while let Ok(walk) = pane.changes.try_recv() {
                let mut byte = 0usize;
                for change in walk {
                    match change {
                        Change::Retain(units) => {
                            byte = byte_after(&pane.mirror, byte, units);
                        }
                        Change::Delete(units) => {
                            let end = byte_after(&pane.mirror, byte, units);
                            edits.push(ByteEdit {
                                at: byte,
                                delete: end - byte,
                                insert: String::new(),
                            });
                            pane.mirror.replace_range(byte..end, "");
                        }
                        Change::Insert(text) => {
                            pane.mirror.insert_str(byte, &text);
                            let length = text.len();
                            edits.push(ByteEdit {
                                at: byte,
                                delete: 0,
                                insert: text,
                            });
                            byte += length;
                        }
                    }
                }
            }
            if !edits.is_empty() {
                all.push((pane.id.clone(), edits));
            }
        }
        all
    }

    /// Whether the editor's copy of each edited pane is as long as the
    /// document's text. They part on an object among the text, and an edit
    /// at a position the document lacks panics.
    fn mirrors_match(&self, edited: &[(String, Vec<ByteEdit>)]) -> bool {
        let txn = self.awareness.doc().transact();
        edited
            .iter()
            .filter_map(|(id, _)| self.pane(id))
            .all(|pane| is_plain_text(&pane.text, &pane.mirror, &txn))
    }

    fn refresh_peers(&mut self) -> bool {
        let local = self.awareness.client_id();
        let doc = self.awareness.doc();
        let txn = doc.transact();
        let mut peers = self
            .awareness
            .iter()
            .filter(|(client, _)| *client != local && !self.absent.contains(client))
            .filter_map(|(client, state)| {
                let state: PeerState = serde_json::from_str(state.data.as_deref()?).ok()?;
                let user = state.user.unwrap_or(PeerUser {
                    name: None,
                    color: None,
                    rustel: false,
                });
                let cursor = state
                    .cursor
                    .filter(|_| !state.hidden_caret)
                    .and_then(|cursor| serde_json::from_value::<PeerCursor>(cursor).ok());
                // The pane a caret is in is the text its positions resolve
                // into.
                let place = cursor.and_then(|cursor| {
                    let anchor = cursor.anchor.get_offset(&txn)?;
                    let head = cursor.head.get_offset(&txn)?;
                    let pane = self.panes.iter().find(|pane| {
                        let branch: &yrs::branch::Branch = pane.text.as_ref();
                        yrs::branch::BranchPtr::from(branch) == anchor.branch
                    })?;
                    (head.branch == anchor.branch).then(|| {
                        (
                            pane.id.clone(),
                            (
                                byte_at(&pane.mirror, anchor.index),
                                byte_at(&pane.mirror, head.index),
                            ),
                        )
                    })
                });
                let (pane, caret) = match place {
                    Some((pane, caret)) => (Some(pane), Some(caret)),
                    None => (None, None),
                };
                Some(Peer {
                    client: client.get(),
                    name: user
                        .name
                        .as_deref()
                        .map(shown_name)
                        .filter(|name| !name.is_empty())
                        .unwrap_or_else(|| "someone".into()),
                    colour: user.color.unwrap_or_else(|| PALETTE[0].into()),
                    pane,
                    caret,
                })
            })
            .collect::<Vec<_>>();
        peers.sort_by_key(|peer| peer.client);
        peers.truncate(MAX_PEERS);
        let changed = peers != self.peers;
        self.peers = peers;
        changed
    }
}

/// Open pane `id` of the document if its text fits within `budget` bytes:
/// watch its text for other people's edits, and keep an undo history of
/// this Studio's own.
fn open_pane(doc: &Doc, id: &str, target: &str, budget: usize) -> Result<Pane, &'static str> {
    let key = format!("text:{id}");
    {
        let txn = doc.transact();
        if let Some(existing) = txn.get_text(key.as_str())
            && existing.len(&txn) as usize > budget
        {
            return Err(OVERSIZED);
        }
    }
    let text = doc.get_or_insert_text(key);
    let mirror = text.get_string(&doc.transact());
    if mirror.len() > budget {
        return Err(OVERSIZED);
    }
    if !is_plain_text(&text, &mirror, &doc.transact()) {
        return Err(NOT_TEXT);
    }
    let (sender, changes) = channel();
    text.observe(LOCAL, move |txn, event: &TextEvent| {
        if txn
            .origin()
            .is_some_and(|origin| *origin == Origin::from(LOCAL))
        {
            return;
        }
        let walk = event
            .delta(txn)
            .iter()
            .map(|delta| match delta {
                Delta::Retain(length, _) => Change::Retain(*length),
                Delta::Deleted(length) => Change::Delete(*length),
                Delta::Inserted(value, _) => {
                    Change::Insert(yrs::Out::to_string(value.clone(), txn))
                }
            })
            .collect();
        let _ = sender.send(walk);
    });
    let mut undo = UndoManager::with_options(UndoOptions {
        capture_timeout_millis: UNDO_CAPTURE_MS,
        ..UndoOptions::default()
    });
    undo.expand_scope(doc, &text);
    undo.include_origin(LOCAL);
    Ok(Pane {
        id: id.to_owned(),
        target: target.to_owned(),
        text,
        mirror,
        undo,
        changes,
    })
}

/// Whether `mirror` holds every unit that `text` counts.
fn is_plain_text(text: &TextRef, mirror: &str, txn: &impl ReadTxn) -> bool {
    mirror.encode_utf16().count() == text.len(txn) as usize
}

fn total_pane_bytes(panes: &[Pane]) -> usize {
    panes
        .iter()
        .map(|pane| pane.mirror.len())
        .fold(0usize, usize::saturating_add)
}

/// A position as the web editor writes it: `type`, `tname`, `item` and
/// `assoc`, with `null` for the ones that do not apply. The web client's caret code
/// tests `item !== null`, so a missing key reads as present and throws,
/// which turns off every caret on the page.
fn web_position(sticky: &StickyIndex, pane: &str) -> serde_json::Value {
    let mut position = serde_json::json!({
        "type": null,
        "tname": format!("text:{pane}"),
        "item": null,
        "assoc": 0,
    });
    if let Ok(serde_json::Value::Object(fields)) = serde_json::to_value(sticky) {
        for (key, value) in fields {
            position[key] = value;
        }
    }
    position
}

/// The most panes a relay session holds: a Flok web page shows at most 8.
pub const MAX_PANES: usize = 8;

/// Sanity cap on raw entries in the shared `targets` map before refusal.
const MAX_TARGETS_ENTRIES: usize = 64;

/// Maximum byte length of a remote pane identifier.
const MAX_PANE_ID_BYTES: usize = 32;

/// Maximum byte length of a sanitized relay target name.
const MAX_TARGET_BYTES: usize = 64;

/// The most people of a room that Studio reads. A room's server can name
/// any number, and each one costs a read on every change.
const MAX_PEERS: usize = 64;

/// Maximum retained awareness clients per room.
const MAX_AWARENESS_CLIENTS: usize = 256;

/// Maximum awareness entries per room, with the ones of people who left.
const MAX_AWARENESS_ENTRIES: usize = 4096;

/// Maximum byte length of a single remote peer's awareness payload.
const MAX_AWARENESS_CLIENT_BYTES: usize = 4 * 1024;

/// Maximum size of a single incoming awareness frame, in bytes.
const MAX_AWARENESS_BYTES: usize = 256 * 1024;

/// Maximum total text length accepted across all panes of a shared room.
pub(super) const MAX_ROOM_DOC_BYTES: usize = crate::editor::DEFAULT_MAX_DOCUMENT_BYTES;

/// Maximum incoming sync frame size (leaves headroom for Yjs framing metadata).
pub(super) const MAX_ROOM_FRAME_BYTES: usize = MAX_ROOM_DOC_BYTES * 2;

/// Whether `id` is safe as a pane identifier, tab name, and file stem.
fn valid_pane_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_PANE_ID_BYTES
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// A relay target name safe for display and topic routing.
fn sanitize_target(raw: &str) -> String {
    let mut clean = shown_name(raw);
    if clean.len() > MAX_TARGET_BYTES {
        let mut end = MAX_TARGET_BYTES;
        while end > 0 && !clean.is_char_boundary(end) {
            end -= 1;
        }
        clean.truncate(end);
        let trimmed = clean.trim_end().len();
        clean.truncate(trimmed);
    }
    clean
}

/// The most cells a name from the room takes on screen.
const NAME_CELLS: usize = 32;

/// Maximum Unicode scalar values kept in a sanitized name (bounds combining marks).
const NAME_SCALARS: usize = 64;

/// Maximum consecutive zero-width characters (such as combining marks) per cluster.
const MAX_ZERO_WIDTH_RUN: usize = 4;

/// A name as the room may show it: one line of at most 32 cells, with no
/// control character and no invisible format character, such as a
/// direction override or a zero-width space. It comes from someone else's
/// client, and the terminal draws it.
pub(crate) fn shown_name(name: &str) -> String {
    let mut shown = String::new();
    let mut cells = 0;
    let mut scalars = 0;
    let mut zero_width_run = 0;
    for character in name
        .chars()
        .filter(|&character| !character.is_control() && !is_format(character))
    {
        if scalars >= NAME_SCALARS {
            break;
        }
        let width = unicode_width::UnicodeWidthChar::width(character).unwrap_or(0);
        if width == 0 {
            if zero_width_run >= MAX_ZERO_WIDTH_RUN {
                continue;
            }
            zero_width_run += 1;
        } else {
            zero_width_run = 0;
        }
        cells += width;
        if cells > NAME_CELLS {
            break;
        }
        shown.push(character);
        scalars += 1;
    }
    shown.trim().to_owned()
}

/// Whether `character` is a Unicode format character (category Cf): it
/// draws nothing, and can reorder or hide the text around it.
fn is_format(character: char) -> bool {
    matches!(
        character,
        '\u{ad}'
            | '\u{600}'..='\u{605}'
            | '\u{61c}'
            | '\u{6dd}'
            | '\u{70f}'
            | '\u{890}'..='\u{891}'
            | '\u{8e2}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{110bd}'
            | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0001}'
            | '\u{e0020}'..='\u{e007f}'
    )
}

/// The web client numbers panes `"1".."N"`, and any other id sorts after them by name.
pub(super) fn pane_order(a: &str, b: &str) -> std::cmp::Ordering {
    match (a.parse::<u32>(), b.parse::<u32>()) {
        (Ok(a_num), Ok(b_num)) => a_num.cmp(&b_num).then_with(|| a.cmp(b)),
        (Ok(_), Err(_)) => std::cmp::Ordering::Less,
        (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
        _ => a.cmp(b),
    }
}

/// The UTF-16 offset of a byte offset, clamped to a character boundary.
fn utf16_at(text: &str, byte: usize) -> u32 {
    let mut units = 0u32;
    for (at, character) in text.char_indices() {
        if at >= byte {
            break;
        }
        units += character.len_utf16() as u32;
    }
    units
}

/// The byte offset of a UTF-16 offset.
fn byte_at(text: &str, units: u32) -> usize {
    byte_after(text, 0, units)
}

/// The byte offset `units` UTF-16 units after `from`.
fn byte_after(text: &str, from: usize, units: u32) -> usize {
    let mut left = units;
    let mut at = from.min(text.len());
    for character in text[at..].chars() {
        if left == 0 {
            break;
        }
        left = left.saturating_sub(character.len_utf16() as u32);
        at += character.len_utf8();
    }
    at
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn a_name_from_the_room_shows_no_hidden_text_and_fits_32_cells() {
        assert_eq!(shown_name("ev\u{202e}il\u{200b} \u{1b}[2J"), "evil [2J");
        assert_eq!(shown_name(&"名".repeat(40)), "名".repeat(16));
    }

    /// What each side's editors hold, by pane: the edits and panes a room
    /// hands out, applied in order.
    struct Side {
        room: Room,
        editors: BTreeMap<String, String>,
    }

    impl Side {
        fn host(name: &str) -> Self {
            Self::with(
                name,
                Some(Start {
                    target: "strudel",
                    subset: CollabDialect::Rustel,
                }),
            )
        }

        fn guest(name: &str) -> Self {
            Self::with(name, None)
        }

        fn with(name: &str, start: Option<Start>) -> Self {
            Self {
                room: Room::new(name.into(), start, CollabDialect::Rustel),
                editors: BTreeMap::new(),
            }
        }

        fn take(&mut self, received: Received) -> Vec<Vec<u8>> {
            for (pane, edits) in received.edits {
                let editor = self.editors.entry(pane).or_default();
                for edit in edits {
                    editor.replace_range(edit.at..edit.at + edit.delete, &edit.insert);
                }
            }
            self.panes(received.panes);
            received.replies
        }

        fn panes(&mut self, changes: Vec<PaneChange>) {
            for change in changes {
                match change {
                    PaneChange::Added { id, text, .. } => {
                        self.editors.insert(id, text);
                    }
                    PaneChange::Removed { id } => {
                        self.editors.remove(&id);
                    }
                    PaneChange::Retargeted { .. } => {}
                }
            }
        }

        fn type_text(&mut self, pane: &str, text: &str) -> Vec<Vec<u8>> {
            self.editors.insert(pane.to_owned(), text.to_owned());
            self.room.local_text(pane, text).into_iter().collect()
        }

        fn editor(&self, pane: &str) -> &str {
            self.editors.get(pane).map_or("", String::as_str)
        }
    }

    /// Carry frames between the two sides until neither owes the other.
    fn exchange(a: &mut Side, b: &mut Side, mut to_b: Vec<Vec<u8>>, mut to_a: Vec<Vec<u8>>) {
        for _ in 0..16 {
            if to_a.is_empty() && to_b.is_empty() {
                return;
            }
            let mut next_a = Vec::new();
            let mut next_b = Vec::new();
            for frame in to_b.drain(..) {
                let received = b.room.receive(&frame);
                next_a.extend(b.take(received));
            }
            for frame in to_a.drain(..) {
                let received = a.room.receive(&frame);
                next_b.extend(a.take(received));
            }
            to_a = next_a;
            to_b = next_b;
        }
        panic!("the rooms kept talking");
    }

    fn meet(a: &mut Side, b: &mut Side) {
        let (to_b, to_a) = (a.room.opening(), b.room.opening());
        exchange(a, b, to_b, to_a);
    }

    fn panes(side: &Side) -> Vec<(&str, &str)> {
        side.room.panes().collect()
    }

    /// A host writes the first pane of an empty session, with its subset,
    /// and a joiner gets every pane, also one of a target it does not play.
    #[test]
    fn a_joiner_gets_every_pane_and_the_hosts_subset() {
        let mut ana = Side::host("ana");
        let mut ben = Side::guest("ben");
        meet(&mut ana, &mut ben);
        assert_eq!(panes(&ben), [("1", "strudel")]);
        assert_eq!(ben.room.subset(), Some(CollabDialect::Rustel));

        let (id, frame) = ana.room.add_pane("hydra", None).expect("added");
        let changes = ana.room.sync_panes().changes;
        ana.panes(changes);
        exchange(&mut ana, &mut ben, vec![frame], Vec::new());
        assert_eq!(id, "2");
        assert_eq!(panes(&ben), [("1", "strudel"), ("2", "hydra")]);
        assert_eq!(panes(&ana), panes(&ben));
    }

    /// Only the last pane goes, as the web client removes panes, and its
    /// text goes with it.
    #[test]
    fn the_last_pane_goes_with_its_text_on_both_sides() {
        let mut ana = Side::host("ana");
        let mut ben = Side::guest("ben");
        meet(&mut ana, &mut ben);
        let (_, frame) = ana.room.add_pane("strudel", None).expect("added");
        let changes = ana.room.sync_panes().changes;
        ana.panes(changes);
        let mut frames = vec![frame];
        frames.extend(ana.type_text("2", "s(\"hh*4\")"));
        exchange(&mut ana, &mut ben, frames, Vec::new());
        assert_eq!(ben.editor("2"), "s(\"hh*4\")");

        assert!(ana.room.remove_pane("1").is_err(), "pane 1 is not the last");
        let frame = ana.room.remove_pane("2").expect("removed");
        let changes = ana.room.sync_panes().changes;
        ana.panes(changes);
        exchange(&mut ana, &mut ben, vec![frame], Vec::new());
        assert_eq!(panes(&ben), [("1", "strudel")]);
        assert!(!ben.editors.contains_key("2"));
        // The text first: taking a root type waits for every open
        // transaction to end.
        let doc = ben.room.awareness.doc();
        let text = doc.get_or_insert_text("text:2");
        assert_eq!(text.get_string(&doc.transact()), "");
    }

    #[test]
    fn typing_lands_where_it_was_typed_on_both_sides() {
        let mut ana = Side::host("ana");
        let mut ben = Side::guest("ben");
        meet(&mut ana, &mut ben);

        let frames = ana.type_text("1", "s(\"bd 🎵 sd\")");
        exchange(&mut ana, &mut ben, frames, Vec::new());
        assert_eq!(ben.editor("1"), "s(\"bd 🎵 sd\")");

        // Both type at once, on either side of the emoji.
        let from_ana = ana.type_text("1", "s(\"bd hh 🎵 sd\")");
        let from_ben = ben.type_text("1", "s(\"bd 🎵 sd cp\")");
        exchange(&mut ana, &mut ben, from_ana, from_ben);
        assert_eq!(ana.editor("1"), "s(\"bd hh 🎵 sd cp\")");
        assert_eq!(ben.editor("1"), ana.editor("1"));
    }

    /// Another client can put an object among the text. The document counts
    /// it as one unit, so a later local edit would name units it lacks.
    #[test]
    fn a_pane_that_holds_an_object_ends_the_session() {
        let mut ana = Side::host("ana");
        let mut ben = Side::guest("ben");
        meet(&mut ana, &mut ben);
        let doc = ben.room.awareness.doc().clone();
        let text = doc.get_or_insert_text("text:1");
        let mut txn = doc.transact_mut();
        text.insert_embed(&mut txn, 0, yrs::Any::from("an object"));
        let update = txn.encode_update_v1();
        drop(txn);
        let frame = Message::Sync(SyncMessage::Update(update)).encode_v1();
        assert_eq!(ana.room.receive(&frame).refused, Some(NOT_TEXT));

        let mut joiner = Side::guest("cy");
        let state = doc
            .transact()
            .encode_state_as_update_v1(&yrs::StateVector::default());
        let frame = Message::Sync(SyncMessage::SyncStep2(state)).encode_v1();
        assert_eq!(joiner.room.receive(&frame).refused, Some(NOT_TEXT));
    }

    /// The server sends the same state again after a drop. It must bring the
    /// person back at once, while one who left meanwhile stays away.
    #[test]
    fn a_reconnect_brings_back_the_people_the_server_names() {
        let mut ana = Side::host("ana");
        let mut ben = Side::guest("ben");
        meet(&mut ana, &mut ben);
        let frame = ben.room.presence_frame().expect("presence");
        assert_eq!(ana.room.peers().len(), 1);
        ana.room.forget_peers();
        assert!(ana.room.peers().is_empty());
        ana.room.receive(&frame);
        assert_eq!(ana.room.peers().len(), 1, "the same state counts");
    }

    #[test]
    fn a_caret_and_name_reach_the_other_side() {
        let mut ana = Side::host("ana");
        let mut ben = Side::guest("ben");
        meet(&mut ana, &mut ben);
        let frames = ana.type_text("1", "note(\"c e g\")");
        exchange(&mut ana, &mut ben, frames, Vec::new());

        let caret = ana.room.local_caret("1", 6, 9).into_iter().collect();
        exchange(&mut ana, &mut ben, caret, Vec::new());
        let peer = &ben.room.peers()[0];
        assert_eq!(peer.name, "ana");
        assert_eq!(peer.colour, ana.room.colour());
        assert_eq!(
            (peer.pane.as_deref(), peer.caret),
            (Some("1"), Some((6, 9)))
        );

        // Text typed before the caret carries it along.
        let frames = ben.type_text("1", "$: note(\"c e g\")");
        exchange(&mut ana, &mut ben, Vec::new(), frames);
        assert_eq!(ben.room.peers()[0].caret, Some((9, 12)));
    }

    #[test]
    fn two_studios_in_one_colour_end_in_two() {
        let mut ana = Side::host("ana");
        let mut ben = Side::guest("ben");
        for side in [&mut ana, &mut ben] {
            side.room.colour = PALETTE[0];
            side.room.publish_presence();
        }
        meet(&mut ana, &mut ben);
        assert_ne!(ana.room.colour(), ben.room.colour());
        let ana_first = ana.room.awareness.client_id() < ben.room.awareness.client_id();
        let first = if ana_first { &ana } else { &ben };
        assert_eq!(first.room.colour(), PALETTE[0], "the lower client keeps it");
        assert_eq!(ben.room.peers()[0].colour, ana.room.colour());
        assert_eq!(ana.room.peers()[0].colour, ben.room.colour());
    }

    #[test]
    fn a_caret_is_written_with_every_key_the_web_editor_reads() {
        let mut ana = Side::host("ana");
        let mut ben = Side::guest("ben");
        meet(&mut ana, &mut ben);
        let _ = ana.type_text("1", "s(\"bd\")");
        // Inside the text, then at its end, where there is no item.
        for at in [2, 7] {
            let _ = ana.room.local_caret("1", at, at);
            let state: serde_json::Value =
                serde_json::from_str(&ana.room.awareness.local_state_raw().expect("state"))
                    .expect("json");
            for end in ["anchor", "head"] {
                let position = &state["cursor"][end];
                for key in ["type", "tname", "item", "assoc"] {
                    assert!(position.get(key).is_some(), "{end} has no {key} at {at}");
                }
                assert_eq!(position["tname"], "text:1");
            }
        }
    }

    #[test]
    fn a_caret_from_the_web_editor_reads_with_its_type_and_tname() {
        let mut ana = Side::host("ana");
        let mut ben = Side::guest("ben");
        meet(&mut ana, &mut ben);
        let frames = ana.type_text("1", "s(\"bd\")");
        exchange(&mut ana, &mut ben, frames, Vec::new());
        let _ = ana.room.local_caret("1", 2, 2);
        let state: serde_json::Value =
            serde_json::from_str(&ana.room.awareness.local_state_raw().expect("state"))
                .expect("json");
        // The browser writes `type` and `tname` beside `item`.
        let item = state["cursor"]["anchor"]["item"].clone();
        let browser = serde_json::json!({
            "anchor": {"type": null, "tname": "text:1", "item": item, "assoc": 0},
            "head": {"type": null, "tname": "text:1", "item": item, "assoc": 0},
        });
        let cursor: PeerCursor = serde_json::from_value(browser).expect("a browser cursor");
        let txn = ben.room.awareness.doc().transact();
        let offset = cursor.anchor.get_offset(&txn).expect("placed");
        assert_eq!(offset.index, 2);
    }

    #[test]
    fn a_quiet_person_stays_until_they_leave() {
        let mut ana = Side::host("ana");
        let mut ben = Side::guest("ben");
        meet(&mut ana, &mut ben);
        let later = Instant::now() + Duration::from_secs(60);
        let _ = ben.room.tick(later);
        assert_eq!(ben.room.peers().len(), 1);

        // A relay server passes on only presence that changed.
        let before = ana.room.awareness.local_state_raw();
        let renewal = ana.room.tick(later).expect("a renewal");
        assert_ne!(ana.room.awareness.local_state_raw(), before);

        let farewell = ana.room.leaving().expect("a farewell");
        exchange(&mut ana, &mut ben, vec![renewal, farewell], Vec::new());
        assert!(ben.room.peers().is_empty());
    }

    /// Undo takes back only your own last edit, and only in the pane it
    /// was asked in.
    #[test]
    fn undo_takes_back_only_your_own_edit_in_its_pane() {
        let mut ana = Side::host("ana");
        let mut ben = Side::guest("ben");
        meet(&mut ana, &mut ben);
        let (_, frame) = ana.room.add_pane("strudel", None).expect("added");
        let changes = ana.room.sync_panes().changes;
        ana.panes(changes);
        let mut frames = vec![frame];
        frames.extend(ana.type_text("1", "s(\"bd\")"));
        frames.extend(ana.type_text("2", "s(\"hh\")"));
        exchange(&mut ana, &mut ben, frames, Vec::new());
        let frames = ben.type_text("1", "s(\"bd\").fast(2)");
        exchange(&mut ana, &mut ben, Vec::new(), frames);

        let (edits, frame) = ana.room.undo("1").expect("pane 1");
        let editor = ana.editors.entry("1".into()).or_default();
        for edit in edits {
            editor.replace_range(edit.at..edit.at + edit.delete, &edit.insert);
        }
        exchange(&mut ana, &mut ben, vec![frame], Vec::new());
        assert_eq!(ana.editor("1"), ".fast(2)");
        assert_eq!(ben.editor("1"), ana.editor("1"));
        assert_eq!(ben.editor("2"), "s(\"hh\")", "pane 2 keeps its text");
    }

    #[test]
    fn an_evaluation_names_the_pane_and_its_range_in_utf16() {
        let mut ana = Side::host("ana");
        let mut ben = Side::guest("ben");
        meet(&mut ana, &mut ben);
        let message = ana.room.evaluation("1", "s(\"🎵\")").expect("pane 1");
        assert_eq!(message.doc_id, "1");
        assert_eq!(message.user, "ana");
        assert_eq!(message.mode, "web");
        assert_eq!((message.from, message.to), (Some(0), Some(7)));
        assert!(ana.room.evaluation("9", "s(\"bd\")").is_none());
    }

    fn utf16_doc() -> Doc {
        Doc::with_options(Options {
            offset_kind: OffsetKind::Utf16,
            ..Options::default()
        })
    }

    fn sync_step2_frame(doc: &Doc) -> Vec<u8> {
        let update = doc
            .transact()
            .encode_state_as_update_v1(&yrs::StateVector::default());
        Message::Sync(SyncMessage::SyncStep2(update)).encode_v1()
    }

    #[test]
    fn invalid_and_case_colliding_pane_ids_are_filtered_and_targets_sanitized() {
        let remote = utf16_doc();
        let targets = remote.get_or_insert_map(TARGETS);
        let long_id = "p".repeat(MAX_PANE_ID_BYTES + 1);
        {
            let mut txn = remote.transact_mut();
            targets.insert(&mut txn, "../escape", "strudel");
            targets.insert(&mut txn, "foo/bar", "strudel");
            targets.insert(&mut txn, "foo\\bar", "strudel");
            targets.insert(&mut txn, "\x1b[31m", "strudel");
            targets.insert(&mut txn, "pane 1", "strudel");
            targets.insert(&mut txn, "", "strudel");
            targets.insert(&mut txn, long_id.as_str(), "strudel");
            targets.insert(&mut txn, "a", "hydra");
            targets.insert(&mut txn, "A", "strudel");
            targets.insert(&mut txn, "1", "\x1b\u{202e}hydra\u{200b}\n");
        }

        let mut guest = Room::new("guest".into(), None, CollabDialect::Rustel);
        let received = guest.receive(&sync_step2_frame(&remote));
        assert_eq!(received.refused, None);
        assert_eq!(
            guest.panes().collect::<Vec<_>>(),
            vec![("1", "hydra"), ("A", "strudel")]
        );
        let combining = "a\u{0301}".repeat(32);
        let clean = sanitize_target(&combining);
        assert!(clean.len() <= MAX_TARGET_BYTES);
    }

    #[test]
    fn excessive_targets_refuse_without_opening_panes_or_sending_replies() {
        let remote = utf16_doc();
        let targets = remote.get_or_insert_map(TARGETS);
        let text = remote.get_or_insert_text("text:1");
        {
            let mut txn = remote.transact_mut();
            text.insert(&mut txn, 0, "s(\"bd\")");
            for index in 1..=(MAX_TARGETS_ENTRIES + 1) {
                targets.insert(&mut txn, index.to_string(), "strudel");
            }
        }

        let mut guest = Room::new("guest".into(), None, CollabDialect::Rustel);
        let received = guest.receive(&sync_step2_frame(&remote));
        assert_eq!(received.refused, Some(OVERSIZED));
        assert!(received.replies.is_empty());
        assert!(!received.joined);
        assert!(received.panes.is_empty());
        assert!(received.edits.is_empty());
        assert_eq!(guest.panes().count(), 0);
        assert!(!guest.is_joined());

        // Within the sanity limit, valid panes are capped at MAX_PANES in order.
        let capped_doc = utf16_doc();
        let capped_targets = capped_doc.get_or_insert_map(TARGETS);
        {
            let mut txn = capped_doc.transact_mut();
            for index in 1..=(MAX_PANES + 4) {
                capped_targets.insert(&mut txn, index.to_string(), "strudel");
            }
        }
        let mut bounded = Room::new("bounded".into(), None, CollabDialect::Rustel);
        let received = bounded.receive(&sync_step2_frame(&capped_doc));
        assert_eq!(received.refused, None);
        assert_eq!(bounded.panes().count(), MAX_PANES);
        let ids: Vec<&str> = bounded.panes().map(|(id, _)| id).collect();
        assert_eq!(ids, ["1", "2", "3", "4", "5", "6", "7", "8"]);
    }

    #[test]
    fn strudel_ceiling_and_first_pane_subset_cannot_be_widened() {
        // Peer writes subsets["1"] = "rustel", but local ceiling is Strudel.
        let remote = utf16_doc();
        let targets = remote.get_or_insert_map(TARGETS);
        let subsets = remote.get_or_insert_map(SUBSETS);
        {
            let mut txn = remote.transact_mut();
            targets.insert(&mut txn, "1", "strudel");
            subsets.insert(&mut txn, "1", "rustel");
        }
        let mut capped = Room::new("guest".into(), None, CollabDialect::Strudel);
        let received = capped.receive(&sync_step2_frame(&remote));
        assert!(received.joined);
        assert_eq!(capped.subset(), Some(CollabDialect::Strudel));

        // Adding pane 2 with "rustel" does not widen a Strudel-capped room.
        let update = {
            let mut txn = remote.transact_mut();
            targets.insert(&mut txn, "2", "strudel");
            subsets.insert(&mut txn, "2", "rustel");
            txn.encode_update_v1()
        };
        let received = capped.receive(&Message::Sync(SyncMessage::Update(update)).encode_v1());
        assert_eq!(received.subset, None);
        assert_eq!(capped.subset(), Some(CollabDialect::Strudel));

        // Locally adding a pane preserves Strudel even if Rustel is requested.
        let (added_id, _) = capped
            .add_pane("strudel", Some(CollabDialect::Rustel))
            .expect("added");
        let _ = capped.sync_panes();
        let txn = capped.awareness.doc().transact();
        let map = txn.get_map(SUBSETS).expect("subsets");
        assert_eq!(
            map.get(&txn, added_id.as_str())
                .map(|value| value.to_string(&txn)),
            Some("strudel".to_owned())
        );

        // Browser-Strudel room (pane 1 has no subset) plus peer pane 2 with "rustel".
        let browser = utf16_doc();
        let b_targets = browser.get_or_insert_map(TARGETS);
        let b_subsets = browser.get_or_insert_map(SUBSETS);
        {
            let mut txn = browser.transact_mut();
            b_targets.insert(&mut txn, "1", "strudel");
            b_targets.insert(&mut txn, "2", "strudel");
            b_subsets.insert(&mut txn, "2", "rustel");
        }
        let mut guest = Room::new("guest".into(), None, CollabDialect::Rustel);
        let received = guest.receive(&sync_step2_frame(&browser));
        assert!(received.joined);
        assert_eq!(
            guest.subset(),
            Some(CollabDialect::Strudel),
            "pane 2 subset must not override pane 1"
        );

        // A later write setting subsets["1"] = "rustel" cannot widen a latched Strudel room.
        let widen = {
            let mut txn = browser.transact_mut();
            b_subsets.insert(&mut txn, "1", "rustel");
            txn.encode_update_v1()
        };
        let received = guest.receive(&Message::Sync(SyncMessage::Update(widen)).encode_v1());
        assert_eq!(received.subset, None);
        assert_eq!(guest.subset(), Some(CollabDialect::Strudel));
    }

    #[test]
    fn total_bytes_across_multiple_panes_refuses_without_opening_overflow_pane() {
        let remote = utf16_doc();
        let targets = remote.get_or_insert_map(TARGETS);
        let text1 = remote.get_or_insert_text("text:1");
        let half_plus = "a".repeat(MAX_ROOM_DOC_BYTES / 2 + 1024);
        {
            let mut txn = remote.transact_mut();
            targets.insert(&mut txn, "1", "strudel");
            text1.insert(&mut txn, 0, "bd");
        }

        let mut guest = Room::new("guest".into(), None, CollabDialect::Rustel);
        let joined = guest.receive(&sync_step2_frame(&remote));
        assert!(joined.joined);
        // Grow pane 1 locally so the incoming frame for pane 2 is below MAX_ROOM_DOC_BYTES
        // on its own while the combined total across panes exceeds MAX_ROOM_DOC_BYTES.
        let _ = guest.local_text("1", &half_plus);

        let text2 = remote.get_or_insert_text("text:2");
        let add_pane2 = {
            let mut txn = remote.transact_mut();
            targets.insert(&mut txn, "2", "strudel");
            text2.insert(&mut txn, 0, &half_plus);
            txn.encode_update_v1()
        };
        let frame = Message::Sync(SyncMessage::Update(add_pane2)).encode_v1();
        let received = guest.receive(&frame);
        assert_eq!(received.refused, Some(OVERSIZED));
        assert!(received.replies.is_empty());
        assert!(received.panes.is_empty());
        assert!(received.edits.is_empty());
        assert!(!received.joined);
        assert!(guest.text("2").is_none(), "overflow pane must not open");
    }

    #[test]
    fn removing_the_caret_pane_emits_a_presence_reply_clearing_the_caret() {
        let mut ana = Side::host("ana");
        let mut ben = Side::guest("ben");
        meet(&mut ana, &mut ben);
        let (_, add_frame) = ana.room.add_pane("strudel", None).expect("added");
        let changes = ana.room.sync_panes().changes;
        ana.panes(changes);
        let mut frames = vec![add_frame];
        frames.extend(ana.type_text("2", "s(\"hh\")"));
        exchange(&mut ana, &mut ben, frames, Vec::new());

        let caret_frame = ben.room.local_caret("2", 1, 1).expect("caret");
        exchange(&mut ana, &mut ben, Vec::new(), vec![caret_frame]);
        assert_eq!(ana.room.peers()[0].pane.as_deref(), Some("2"));

        let remove_frame = ana.room.remove_pane("2").expect("removed");
        let changes = ana.room.sync_panes().changes;
        ana.panes(changes);
        let received = ben.room.receive(&remove_frame);
        assert!(
            !received.replies.is_empty(),
            "removing the caret pane must emit a presence reply"
        );
        for reply in received.replies {
            let _ = ana.room.receive(&reply);
        }
        assert_eq!(ana.room.peers()[0].pane, None);
        assert_eq!(ana.room.peers()[0].caret, None);
    }

    #[test]
    fn trim_awareness_drops_oversized_remote_clients_and_keeps_local() {
        let mut room = Room::new("local".into(), None, CollabDialect::Rustel);
        let local_id = room.awareness.client_id();

        let mut big_peer = Awareness::new(Doc::new());
        let big_id = big_peer.client_id();
        let big_payload = format!(
            r#"{{"user":{{"name":"{}"}}}}"#,
            "x".repeat(MAX_AWARENESS_CLIENT_BYTES + 128)
        );
        big_peer.set_local_state_raw(big_payload);
        let big_frame = Message::Awareness(big_peer.update().expect("big awareness")).encode_v1();
        let _ = room.receive(&big_frame);

        let mut ok_peer = Awareness::new(Doc::new());
        let ok_id = ok_peer.client_id();
        ok_peer.set_local_state_raw(r##"{"user":{"name":"ok","color":"#30bced"}}"##);
        let ok_frame = Message::Awareness(ok_peer.update().expect("ok awareness")).encode_v1();
        let _ = room.receive(&ok_frame);

        assert!(room.awareness.local_state_raw().is_some());
        assert_eq!(room.awareness.client_id(), local_id);
        let big_data = room
            .awareness
            .iter()
            .find(|(client, _)| *client == big_id)
            .and_then(|(_, state)| state.data);
        assert!(
            big_data.is_none(),
            "oversized remote client must be dropped"
        );
        let ok_data = room
            .awareness
            .iter()
            .find(|(client, _)| *client == ok_id)
            .and_then(|(_, state)| state.data);
        assert!(ok_data.is_some(), "normal remote client must remain");
    }
}
