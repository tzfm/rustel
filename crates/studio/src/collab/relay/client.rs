//! One Studio in a relay session, with every pane: the room on this
//! thread, the link on its own, and the queue between them.

use std::collections::VecDeque;
use std::time::Instant;

use super::MAX_PANES;
use super::link::{Down, Link};
use super::room::{EvalMessage, PaneChange, Room, Start, shown_name};
use super::target::{RelayTarget, eval_topic, language_of, targets};
use crate::collab::{ByteEdit, CollabDialect, CollabEvent, CollabStatus, Peer};

const WAITING: usize = 1024;

pub struct CollabSession {
    pub target: RelayTarget,
    pub status: CollabStatus,
    room: Room,
    link: Link,
    /// Document frames awaiting space. A full queue is replaced by a snapshot.
    waiting: VecDeque<Vec<u8>>,
    /// Events this Studio's own changes made, handed out with the next poll.
    pending: Vec<CollabEvent>,
}

impl CollabSession {
    /// Join `target` as `name`. A host passes `start`, the first pane it
    /// writes when the session has none.
    pub fn connect(
        target: RelayTarget,
        start: Option<Start>,
        name: String,
    ) -> std::io::Result<Self> {
        // Every target Studio plays is heard, since a pane of any of them
        // can be added at any time.
        let topics = targets()
            .map(|relay_target| eval_topic(&target.room, relay_target))
            .collect();
        let link = Link::start(target.ws_url.clone(), target.pubsub_url.clone(), topics)?;
        Ok(Self::with_link(target, start, name, link))
    }

    pub(super) fn with_link(
        target: RelayTarget,
        start: Option<Start>,
        name: String,
        link: Link,
    ) -> Self {
        Self {
            target,
            status: CollabStatus::Connecting,
            room: Room::new(name, start),
            link,
            waiting: VecDeque::new(),
            pending: Vec::new(),
        }
    }

    pub fn state(&self) -> &Room {
        &self.room
    }

    pub fn peers(&self) -> &[Peer] {
        self.room.peers()
    }

    pub fn is_joined(&self) -> bool {
        self.room.is_joined()
    }

    /// The session's subset. A session with none, such as one started on
    /// the Strudel web page, is [`CollabDialect::Strudel`].
    pub fn subset(&self) -> CollabDialect {
        self.room.subset().unwrap_or_default()
    }

    /// Take what the network brought.
    pub fn poll(&mut self) -> Vec<CollabEvent> {
        let mut events = std::mem::take(&mut self.pending);
        while let Some(down) = self.link.try_recv() {
            match down {
                Down::DocOpened => {
                    // What waited was for the last connection: the resync
                    // that opens this one carries it.
                    self.waiting.clear();
                    for frame in self.room.opening() {
                        self.send(frame);
                    }
                    if self.room.is_joined() {
                        self.set_status(CollabStatus::Connected, &mut events);
                    }
                }
                Down::Doc(frame) => {
                    let received = self.room.receive(&frame);
                    for reply in received.replies {
                        self.send(reply);
                    }
                    if received.oversized {
                        events.push(CollabEvent::Refused(
                            "the session's text exceeds the editor size limit".into(),
                        ));
                        continue;
                    }
                    for (pane, edits) in received.edits {
                        events.push(CollabEvent::Edits { pane, edits });
                    }
                    if received.joined {
                        self.set_status(CollabStatus::Connected, &mut events);
                        events.push(CollabEvent::Joined {
                            focus: self.target.doc_id.clone(),
                        });
                    }
                    events.extend(received.panes.into_iter().map(pane_event));
                    if let Some(subset) = received.subset {
                        events.push(CollabEvent::Subset(subset));
                    }
                    if received.peers_changed {
                        events.push(CollabEvent::Peers);
                    }
                }
                Down::DocClosed(reason) => {
                    self.set_status(CollabStatus::Reconnecting(reason), &mut events);
                    if self.room.forget_peers() {
                        events.push(CollabEvent::Peers);
                    }
                }
                Down::Published {
                    topic,
                    message,
                    from_me,
                } => {
                    if from_me {
                        continue;
                    }
                    let Ok(message) = serde_json::from_value::<EvalMessage>(message) else {
                        continue;
                    };
                    // Only a pane of the topic's own target plays it.
                    let heard = self.room.panes().any(|(pane, target)| {
                        pane == message.doc_id && eval_topic(&self.target.room, target) == topic
                    });
                    if heard {
                        events.push(CollabEvent::Evaluated {
                            pane: message.doc_id,
                            user: shown_name(&message.user),
                            body: message.body,
                        });
                    }
                }
            }
        }
        self.flush();
        if let Some(frame) = self.room.tick(Instant::now()) {
            self.send(frame);
        }
        events
    }

    /// Pane `pane`'s text changed here.
    pub fn push_text(&mut self, pane: &str, text: &str) {
        if let Some(frame) = self.room.local_text(pane, text) {
            self.send(frame);
        }
    }

    /// The caret moved here, in pane `pane`.
    pub fn push_caret(&mut self, pane: &str, anchor: usize, head: usize) {
        if let Some(frame) = self.room.local_caret(pane, anchor, head) {
            self.send(frame);
        }
    }

    /// Undo this Studio's own last edit in `pane`. `None` when there is no
    /// such pane.
    pub fn undo(&mut self, pane: &str) -> Option<Vec<ByteEdit>> {
        let (edits, frame) = self.room.undo(pane)?;
        self.send_update(frame);
        Some(edits)
    }

    pub fn redo(&mut self, pane: &str) -> Option<Vec<ByteEdit>> {
        let (edits, frame) = self.room.redo(pane)?;
        self.send_update(frame);
        Some(edits)
    }

    /// Add a pane of `target` for everyone. It arrives with the next poll.
    pub fn add_pane(&mut self, target: &str) -> Result<(), String> {
        if self.room.panes().count() >= MAX_PANES {
            return Err(format!("{MAX_PANES} panes, the most a session holds"));
        }
        let subset = self.room.subset();
        let (_, frame) = self
            .room
            .add_pane(target, subset)
            .ok_or("could not add a pane")?;
        self.send_update(frame);
        let changes = self.room.sync_panes();
        self.pending.extend(changes.into_iter().map(pane_event));
        Ok(())
    }

    /// Whether `pane` can be removed, else why not.
    pub fn removable(&self, pane: &str) -> Result<(), String> {
        self.room.removable(pane).map_err(str::to_owned)
    }

    /// Remove `pane` for everyone. It goes with the next poll.
    pub fn remove_pane(&mut self, pane: &str) -> Result<(), String> {
        let frame = self.room.remove_pane(pane)?;
        self.send_update(frame);
        let changes = self.room.sync_panes();
        self.pending.extend(changes.into_iter().map(pane_event));
        Ok(())
    }

    /// Ask everyone in the room to play `body` in `pane`, as the web
    /// client's Ctrl+Enter does. Returns `true` when queued for delivery.
    pub fn publish_evaluation(&mut self, pane: &str, body: &str) -> bool {
        let Some(topic) = self
            .room
            .panes()
            .find(|(id, _)| *id == pane)
            .map(|(_, target)| eval_topic(&self.target.room, target))
        else {
            return false;
        };
        let Some(message) = self.room.evaluation(pane, body) else {
            return false;
        };
        let Ok(message) = serde_json::to_value(message) else {
            return false;
        };
        self.link.publish(&topic, message);
        true
    }

    /// Leave the room, saying goodbye so the others drop this caret at once.
    pub fn disconnect(self) {
        drop(self);
    }

    fn send_update(&mut self, frame: Vec<u8>) {
        if !frame.is_empty() {
            self.send(frame);
        }
    }

    fn send(&mut self, frame: Vec<u8>) {
        if !self.waiting.is_empty() {
            self.wait(frame);
            self.flush();
            return;
        }
        if let Err(frame) = self.link.send_doc(frame) {
            self.wait(frame);
        }
    }

    fn wait(&mut self, frame: Vec<u8>) {
        if self.waiting.len() >= WAITING {
            self.waiting.clear();
            self.waiting.extend(self.room.resync());
        } else {
            self.waiting.push_back(frame);
        }
    }

    fn flush(&mut self) {
        while let Some(frame) = self.waiting.pop_front() {
            if let Err(frame) = self.link.send_doc(frame) {
                self.waiting.push_front(frame);
                return;
            }
        }
    }

    fn set_status(&mut self, status: CollabStatus, events: &mut Vec<CollabEvent>) {
        if self.status != status {
            self.status = status.clone();
            events.push(CollabEvent::Status(status));
        }
    }
}

/// A change to the room's panes, as Studio hears it: the language a pane
/// plays in, or none when Studio does not play its target.
fn pane_event(change: PaneChange) -> CollabEvent {
    match change {
        PaneChange::Added { id, target, text } => CollabEvent::PaneAdded {
            pane: id,
            language: language_of(&target),
            kind: target,
            text,
        },
        PaneChange::Retargeted { id, target } => CollabEvent::PaneRetargeted {
            pane: id,
            language: language_of(&target),
            kind: target,
        },
        PaneChange::Removed { id } => CollabEvent::PaneRemoved { pane: id },
    }
}

impl Drop for CollabSession {
    fn drop(&mut self) {
        let farewell = self.room.leaving();
        self.link.close(farewell);
    }
}
