//! Flok, the shared live-coding editor (flok.cc, or a Flok server of your
//! own): its document, presence and evaluation channels.

mod client;
mod link;
mod room;
mod target;

use super::{ByteEdit, CollabEvent, CollabStatus, Peer, Platform, Session};
use client::CollabSession;
use target::parse_flok_target;

pub struct Flok;

impl Platform for Flok {
    fn id(&self) -> &'static str {
        "flok"
    }

    fn name(&self) -> &'static str {
        "Flok"
    }

    fn default_server(&self) -> &'static str {
        "wss://flok.cc"
    }

    fn new_room(&self) -> String {
        format!("rustel-{}", super::room_suffix())
    }

    fn check(&self, server: &str, room: &str) -> Result<(), String> {
        parse_flok_target(server, room)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn join(&self, server: &str, room: &str, name: String) -> Result<Box<dyn Session>, String> {
        let target = parse_flok_target(server, room).map_err(|error| error.to_string())?;
        let session = CollabSession::connect(target, name)
            .map_err(|error| format!("could not start the Flok connection: {error}"))?;
        Ok(Box::new(session))
    }
}

impl Session for CollabSession {
    fn poll(&mut self) -> Vec<CollabEvent> {
        CollabSession::poll(self)
    }

    fn push_text(&mut self, text: &str) {
        CollabSession::push_text(self, text);
    }

    fn push_caret(&mut self, anchor: usize, head: usize) {
        CollabSession::push_caret(self, anchor, head);
    }

    fn undo(&mut self) -> Option<Vec<ByteEdit>> {
        CollabSession::undo(self)
    }

    fn redo(&mut self) -> Option<Vec<ByteEdit>> {
        CollabSession::redo(self)
    }

    fn publish_evaluation(&mut self, body: &str) {
        CollabSession::publish_evaluation(self, body);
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

    fn peers(&self) -> &[Peer] {
        CollabSession::peers(self)
    }

    fn me(&self) -> (&str, &str) {
        let room = self.state();
        (room.name(), room.colour())
    }

    fn platform(&self) -> &'static dyn Platform {
        &Flok
    }

    fn room(&self) -> &str {
        &self.target.room
    }

    fn link(&self) -> &str {
        self.target
            .web_url
            .as_deref()
            .unwrap_or(&self.target.ws_url)
    }

    fn text(&self) -> &str {
        self.state().text()
    }

    fn details(&self) -> Vec<(&'static str, String)> {
        let mut details = vec![("pane", self.state().pane_id().unwrap_or("…").to_owned())];
        if self.target.web_url.is_none() {
            details.push(("server", "y-websocket only, with no evaluations".to_owned()));
        }
        details
    }
}
