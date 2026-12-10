//! One Studio scene joined to one pane of a relay session: the room on
//! this thread, the link on its own, and the queue between them.

use std::collections::VecDeque;
use std::time::Instant;

use super::link::{Down, Link, Up};
use super::room::{EvalMessage, PaneWish, Room, shown_name};
use super::target::{RelayTarget, eval_topic, language_of, plays_only, targets};
use crate::collab::{ByteEdit, CollabDialect, CollabEvent, CollabStatus, Peer};

const WAITING: usize = 1024;

pub struct CollabSession {
    pub target: RelayTarget,
    pub status: CollabStatus,
    room: Room,
    link: Link,
    /// Document frames the link had no room for, sent first next time. At
    /// most `WAITING` of them: past that the socket is stuck, and its
    /// reconnect resyncs the whole document anyway.
    waiting: VecDeque<Up>,
}

impl CollabSession {
    /// Join `target` as `name`, on a new pane of the relay target and subset
    /// `wish`, or on a pane of any target Studio plays when `wish` is `None`.
    pub fn connect(
        target: RelayTarget,
        wish: Option<(&'static str, CollabDialect)>,
        name: String,
    ) -> std::io::Result<Self> {
        // The pane's target is known only once the document arrives, so
        // the evaluations of every target Studio plays are heard.
        let topics = targets()
            .map(|relay_target| eval_topic(&target.room, relay_target))
            .collect();
        let link = Link::start(target.ws_url.clone(), target.pubsub_url.clone(), topics)?;
        let room = Room::new(
            name,
            PaneWish {
                target: wish.map(|(relay_target, _)| relay_target),
                subset: wish.map(|(_, subset)| subset),
                doc_id: target.doc_id.clone(),
            },
        );
        Ok(Self {
            target,
            status: CollabStatus::Connecting,
            room,
            link,
            waiting: VecDeque::new(),
        })
    }

    /// The topic of the bound pane's evaluations.
    fn eval_topic(&self) -> Option<String> {
        let target = self.room.pane_target()?;
        Some(eval_topic(&self.target.room, target))
    }

    pub fn state(&self) -> &Room {
        &self.room
    }

    pub fn peers(&self) -> &[Peer] {
        self.room.peers()
    }

    pub fn is_joined(&self) -> bool {
        self.room.pane_id().is_some()
    }

    /// Take what the network brought.
    pub fn poll(&mut self) -> Vec<CollabEvent> {
        self.flush();
        let mut events = Vec::new();
        while let Some(down) = self.link.try_recv() {
            match down {
                Down::DocOpened => {
                    // What waited was for the last connection: the resync
                    // that opens this one carries it.
                    self.waiting.clear();
                    for frame in self.room.opening() {
                        self.send(Up::Doc(frame));
                    }
                    if self.room.pane_id().is_some() {
                        self.set_status(CollabStatus::Connected, &mut events);
                    }
                }
                Down::Doc(frame) => {
                    let received = self.room.receive(&frame);
                    for reply in received.replies {
                        self.send(Up::Doc(reply));
                    }
                    if let Some(text) = received.joined {
                        let target = self.room.pane_target().unwrap_or_default();
                        match language_of(target) {
                            Some(language) => {
                                self.set_status(CollabStatus::Connected, &mut events);
                                events.push(CollabEvent::Joined {
                                    text,
                                    language,
                                    subset: self.room.pane_subset().unwrap_or_default(),
                                });
                            }
                            None => events.push(CollabEvent::Refused(format!(
                                "the session's pane plays {target} - {}",
                                plays_only()
                            ))),
                        }
                    } else if !received.edits.is_empty() {
                        events.push(CollabEvent::Edits(received.edits));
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
                    if from_me || Some(topic) != self.eval_topic() {
                        continue;
                    }
                    let Ok(message) = serde_json::from_value::<EvalMessage>(message) else {
                        continue;
                    };
                    if Some(message.doc_id.as_str()) == self.room.pane_id() {
                        events.push(CollabEvent::Evaluated {
                            user: shown_name(&message.user),
                            body: message.body,
                        });
                    }
                }
            }
        }
        if let Some(frame) = self.room.tick(Instant::now()) {
            self.send(Up::Doc(frame));
        }
        events
    }

    /// The scene's text changed here.
    pub fn push_text(&mut self, text: &str) {
        if let Some(frame) = self.room.local_text(text) {
            self.send(Up::Doc(frame));
        }
    }

    /// The scene's caret moved here.
    pub fn push_caret(&mut self, anchor: usize, head: usize) {
        if let Some(frame) = self.room.local_caret(anchor, head) {
            self.send(Up::Doc(frame));
        }
    }

    /// Undo this Studio's own last edit. `None` when the pane is not bound.
    pub fn undo(&mut self) -> Option<Vec<ByteEdit>> {
        let (edits, frame) = self.room.undo()?;
        self.send_update(frame);
        Some(edits)
    }

    pub fn redo(&mut self) -> Option<Vec<ByteEdit>> {
        let (edits, frame) = self.room.redo()?;
        self.send_update(frame);
        Some(edits)
    }

    /// Ask everyone in the room to play `body`, as the web client's Ctrl+Enter
    /// does.
    pub fn publish_evaluation(&mut self, body: &str) {
        let Some(message) = self.room.evaluation(body) else {
            return;
        };
        let Ok(message) = serde_json::to_value(message) else {
            return;
        };
        let Some(topic) = self.eval_topic() else {
            return;
        };
        self.send(Up::Publish { topic, message });
    }

    /// Leave the room, saying goodbye so the others drop this caret at once.
    pub fn disconnect(self) {
        drop(self);
    }

    fn send_update(&mut self, frame: Vec<u8>) {
        if !frame.is_empty() {
            self.send(Up::Doc(frame));
        }
    }

    fn send(&mut self, message: Up) {
        if !self.waiting.is_empty() {
            self.wait(message);
            self.flush();
            return;
        }
        if let Err(message) = self.link.send(message) {
            self.wait(message);
        }
    }

    fn wait(&mut self, message: Up) {
        if self.waiting.len() >= WAITING {
            self.waiting.clear();
        }
        self.waiting.push_back(message);
    }

    fn flush(&mut self) {
        while let Some(message) = self.waiting.pop_front() {
            if let Err(message) = self.link.send(message) {
                self.waiting.push_front(message);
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

impl Drop for CollabSession {
    fn drop(&mut self) {
        let farewell = self.room.leaving();
        self.link.close(farewell);
    }
}
