//! A relay server: it shares a session's text and people as a Yjs document
//! over WebSocket, and passes evaluations between clients on a pubsub
//! channel. It runs no code. Flok servers are relays, and a rustel server
//! can be one.

mod client;
mod link;
mod room;
mod target;

use super::{
    ByteEdit, CollabDialect, CollabEvent, CollabProtocol, CollabStatus, NewSession, Peer, Session,
};
use client::CollabSession;
use room::{MAX_PANES, Start};
use rustel_transpiler::Language;
use target::{parse_target, plays_only, target_of};

pub struct Relay;

impl CollabProtocol for Relay {
    fn id(&self) -> &'static str {
        "relay"
    }

    fn name(&self) -> &'static str {
        "relay"
    }

    fn max_panes(&self) -> usize {
        MAX_PANES
    }

    fn pane_order(&self, left: &str, right: &str) -> std::cmp::Ordering {
        room::pane_order(left, right)
    }

    fn new_room(&self) -> String {
        format!("rustel-{}", super::room_suffix())
    }

    fn check(&self, server: &str, room: &str) -> Result<(), String> {
        parse_target(server, room)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn plays(&self, language: Language) -> Result<(), String> {
        target_of(language).map(|_| ()).ok_or_else(plays_only)
    }

    fn join_with_dialect(
        &self,
        server: &str,
        room: &str,
        start: Option<NewSession>,
        max_dialect: CollabDialect,
        name: String,
    ) -> Result<Box<dyn Session>, String> {
        let start = match start {
            Some(start) => Some(Start {
                target: target_of(start.language).ok_or_else(plays_only)?,
                subset: start.subset.clamp(max_dialect),
            }),
            None => None,
        };
        let target = parse_target(server, room).map_err(|error| error.to_string())?;
        let session = CollabSession::connect(target, start, max_dialect, name)
            .map_err(|error| format!("could not reach the server: {error}"))?;
        Ok(Box::new(session))
    }
}

impl Session for CollabSession {
    fn poll(&mut self) -> Vec<CollabEvent> {
        CollabSession::poll(self)
    }

    fn push_text(&mut self, pane: &str, text: &str) {
        CollabSession::push_text(self, pane, text);
    }

    fn push_caret(&mut self, pane: &str, anchor: usize, head: usize) {
        CollabSession::push_caret(self, pane, anchor, head);
    }

    fn undo(&mut self, pane: &str) -> Option<Vec<ByteEdit>> {
        CollabSession::undo(self, pane)
    }

    fn redo(&mut self, pane: &str) -> Option<Vec<ByteEdit>> {
        CollabSession::redo(self, pane)
    }

    fn add_pane(&mut self, language: Language) -> Result<(), String> {
        let target = target_of(language).ok_or_else(plays_only)?;
        CollabSession::add_pane(self, target)
    }

    fn removable(&self, pane: &str) -> Result<(), String> {
        CollabSession::removable(self, pane)
    }

    fn remove_pane(&mut self, pane: &str) -> Result<(), String> {
        CollabSession::remove_pane(self, pane)
    }

    fn publish_evaluation(&mut self, pane: &str, body: &str) -> bool {
        CollabSession::publish_evaluation(self, pane, body)
    }

    fn leave(self: Box<Self>) {
        CollabSession::disconnect(*self);
    }

    fn status(&self) -> &CollabStatus {
        &self.status
    }

    fn is_joined(&self) -> bool {
        CollabSession::is_joined(self)
    }

    fn subset(&self) -> CollabDialect {
        CollabSession::subset(self)
    }

    fn peers(&self) -> &[Peer] {
        CollabSession::peers(self)
    }

    fn me(&self) -> (&str, &str) {
        let room = self.state();
        (room.name(), room.colour())
    }

    fn room(&self) -> &str {
        &self.target.room
    }

    fn link(&self) -> &str {
        &self.target.share_url
    }

    fn text(&self, pane: &str) -> Option<&str> {
        self.state().text(pane)
    }

    fn details(&self) -> Vec<(&'static str, String)> {
        let mut details = Vec::new();
        if self.target.pubsub_url.is_none() {
            details.push(("server", "y-websocket only, with no evaluations".to_owned()));
        }
        details
    }
}
