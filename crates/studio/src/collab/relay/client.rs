//! One Studio in a relay session, with every pane: the room on this
//! thread, the link on its own, and the queue between them.

use std::collections::VecDeque;
use std::time::Instant;

use super::link::{Down, Link};
use super::room::{EvalMessage, MAX_PANES, PaneChange, Room, Start, shown_name};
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
    /// writes when the session has none. `max_dialect` caps the subset.
    pub fn connect(
        target: RelayTarget,
        start: Option<Start>,
        max_dialect: CollabDialect,
        name: String,
    ) -> std::io::Result<Self> {
        // Every target Studio plays is heard, since a pane of any of them
        // can be added at any time.
        let topics = targets()
            .map(|relay_target| eval_topic(&target.room, relay_target))
            .collect();
        let link = Link::start(target.ws_url.clone(), target.pubsub_url.clone(), topics)?;
        Ok(Self::with_link(target, start, max_dialect, name, link))
    }

    pub(super) fn with_link(
        target: RelayTarget,
        start: Option<Start>,
        max_dialect: CollabDialect,
        name: String,
        link: Link,
    ) -> Self {
        Self {
            target,
            status: CollabStatus::Connecting,
            room: Room::new(name, start, max_dialect),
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
                    if received.oversized {
                        events.clear();
                        events.push(CollabEvent::Refused(
                            "the session's text exceeds the editor size limit".into(),
                        ));
                        return events;
                    }
                    for reply in received.replies {
                        self.send(reply);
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
                        let user = Some(shown_name(&message.user))
                            .filter(|name| !name.is_empty())
                            .unwrap_or_else(|| "someone".to_owned());
                        events.push(CollabEvent::Evaluated {
                            pane: message.doc_id,
                            user,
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
        let synced = self.room.sync_panes();
        if let Some(presence) = synced.presence {
            self.send(presence);
        }
        self.pending
            .extend(synced.changes.into_iter().map(pane_event));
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
        let synced = self.room.sync_panes();
        if let Some(presence) = synced.presence {
            self.send(presence);
        }
        self.pending
            .extend(synced.changes.into_iter().map(pane_event));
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
        self.link.publish(&topic, message)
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use serde_json::json;
    use yrs::sync::{Awareness, DefaultProtocol, Message, Protocol, SyncMessage};
    use yrs::updates::decoder::Decode;
    use yrs::updates::encoder::Encode;
    use yrs::{Doc, Map, OffsetKind, Options, ReadTxn, StateVector, Text, Transact};

    use super::super::link::TestLink;
    use super::super::room::MAX_ROOM_DOC_BYTES;
    use super::super::target::parse_target;
    use super::*;

    fn utf16_doc() -> Doc {
        Doc::with_options(Options {
            offset_kind: OffsetKind::Utf16,
            ..Options::default()
        })
    }

    fn sync_step2_frame(doc: &Doc) -> Vec<u8> {
        let update = doc
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        Message::Sync(SyncMessage::SyncStep2(update)).encode_v1()
    }

    #[test]
    fn oversized_frame_clears_prior_batch_events_skips_replies_and_stops_polling() {
        let (link, harness) = TestLink::pair(16, true);
        let target = parse_target("https://relay.invalid", "jam").expect("target");
        let mut session =
            CollabSession::with_link(target, None, CollabDialect::Rustel, "guest".into(), link);

        let peer_doc = utf16_doc();
        let targets = peer_doc.get_or_insert_map("targets");
        let text1 = peer_doc.get_or_insert_text("text:1");
        {
            let mut txn = peer_doc.transact_mut();
            targets.insert(&mut txn, "1", "strudel");
            text1.insert(&mut txn, 0, "bd");
        }
        harness
            .inbox
            .send(Down::Doc(sync_step2_frame(&peer_doc)))
            .expect("send sync2");
        let _ = session.poll();
        assert_eq!(session.status, CollabStatus::Connected);

        let half_plus = "a".repeat(MAX_ROOM_DOC_BYTES / 2 + 1024);
        session.push_text("1", &half_plus);
        while harness.try_recv_doc().is_some() {}

        let edit_update = {
            let mut txn = peer_doc.transact_mut();
            text1.insert(&mut txn, 0, "sd ");
            txn.encode_update_v1()
        };
        let text2 = peer_doc.get_or_insert_text("text:2");
        let overflow_update = {
            let mut txn = peer_doc.transact_mut();
            targets.insert(&mut txn, "2", "strudel");
            text2.insert(&mut txn, 0, &half_plus);
            txn.encode_update_v1()
        };

        harness
            .inbox
            .send(Down::Doc(
                Message::Sync(SyncMessage::Update(edit_update)).encode_v1(),
            ))
            .expect("send edit");
        harness
            .inbox
            .send(Down::Doc(
                Message::Sync(SyncMessage::Update(overflow_update)).encode_v1(),
            ))
            .expect("send overflow");
        harness
            .inbox
            .send(Down::DocClosed("must not be processed".into()))
            .expect("send trailing close");

        let events = session.poll();
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], CollabEvent::Refused(_)));
        assert_eq!(
            session.status,
            CollabStatus::Connected,
            "frames buffered after an oversized frame must not be processed"
        );
        assert!(
            harness.try_recv_doc().is_none(),
            "refusal must not send replies"
        );
        assert!(session.state().text("2").is_none());
    }

    #[test]
    fn strudel_ceiling_add_pane_preserves_strudel_and_publish_checks_pubsub_connection() {
        let (link, harness) = TestLink::pair(16, false);
        let target = parse_target("https://relay.invalid", "jam").expect("target");
        let mut session =
            CollabSession::with_link(target, None, CollabDialect::Strudel, "guest".into(), link);

        let peer_doc = utf16_doc();
        let targets = peer_doc.get_or_insert_map("targets");
        let subsets = peer_doc.get_or_insert_map("subsets");
        {
            let mut txn = peer_doc.transact_mut();
            targets.insert(&mut txn, "1", "strudel");
            subsets.insert(&mut txn, "1", "rustel");
        }
        harness
            .inbox
            .send(Down::Doc(sync_step2_frame(&peer_doc)))
            .expect("send sync2");
        let _ = session.poll();
        while harness.try_recv_doc().is_some() {}

        assert_eq!(session.subset(), CollabDialect::Strudel);
        session.add_pane("strudel").expect("add pane");
        assert_eq!(session.subset(), CollabDialect::Strudel);

        let wire_frame = harness.try_recv_doc().expect("add_pane frame");
        let message = Message::decode_v1(&wire_frame).expect("decode frame");
        let mut observer = Awareness::new(utf16_doc());
        let _ = DefaultProtocol
            .handle_message(&mut observer, message)
            .expect("apply update");
        let txn = observer.doc().transact();
        let map = txn.get_map("subsets").expect("subsets map");
        assert_eq!(
            map.get(&txn, "2").map(|value| value.to_string(&txn)),
            Some("strudel".to_owned())
        );

        assert!(
            !session.publish_evaluation("1", "s(\"bd\")"),
            "disconnected pubsub must report false"
        );
        assert!(harness.try_recv_pubsub().is_none());

        harness.pubsub_connected.store(true, Ordering::Release);
        assert!(session.publish_evaluation("1", "s(\"bd\")"));
        assert!(harness.try_recv_pubsub().is_some());
    }

    #[test]
    fn published_eval_with_blank_sanitized_user_falls_back_to_someone() {
        let (link, harness) = TestLink::pair(16, true);
        let target = parse_target("https://relay.invalid", "jam").expect("target");
        let mut session =
            CollabSession::with_link(target, None, CollabDialect::Strudel, "guest".into(), link);

        let peer_doc = utf16_doc();
        let targets = peer_doc.get_or_insert_map("targets");
        {
            let mut txn = peer_doc.transact_mut();
            targets.insert(&mut txn, "1", "strudel");
        }
        harness
            .inbox
            .send(Down::Doc(sync_step2_frame(&peer_doc)))
            .expect("send sync2");
        let _ = session.poll();

        harness
            .inbox
            .send(Down::Published {
                topic: eval_topic("jam", "strudel"),
                message: json!({
                    "docId": "1",
                    "body": "s(\"bd\")",
                    "user": "\u{202e}\u{200b}   ",
                    "mode": "web",
                }),
                from_me: false,
            })
            .expect("send eval");

        let events = session.poll();
        assert!(matches!(
            events.as_slice(),
            [CollabEvent::Evaluated { pane, user, body }]
                if pane == "1" && user == "someone" && body == "s(\"bd\")"
        ));
    }
}
