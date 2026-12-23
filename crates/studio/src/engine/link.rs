//! The Link session's side of the engine: turning it on and off,
//! following its tempo and phase, and telling it what this studio plays.

use std::time::Instant;

use rustel_runtime::link::Link;
use rustel_runtime::midi_clock::{self, ClockEstimate};

/// Four beats to the cycle, as the session's bpm turns into scheduler
/// cycles per second.
fn cps_of_bpm(bpm: f64) -> f64 {
    bpm / 240.0
}

impl super::StudioEngine {
    /// Join, lead or leave the Link session. Joining founds a session
    /// standing where the score stands, so nothing moves until the
    /// network says otherwise. The MIDI clock in steps aside: one
    /// outside clock leads at a time.
    pub fn set_link(&mut self, on: bool) -> Result<(), String> {
        if on == self.link.is_some() {
            return Ok(());
        }
        if !on {
            self.link = None;
            self.link_playing_sent = None;
            self.update_pattern_tempo();
            self.return_to_score_tempo();
            return Ok(());
        }
        if self.clock_in.is_some() {
            self.set_clock_in(None)?;
        }
        let bpm = midi_clock::bpm(self.session.cps());
        let cycle = self.live.as_ref().map_or(0.0, |live| {
            self.session.cycle_at_time(live.device.clock_seconds())
        });
        let link = Link::start(bpm, cycle).map_err(|error| format!("Link: {error}"))?;
        self.link = Some(link);
        self.link_playing_sent = None;
        self.follower = midi_clock::Follower::default();
        self.update_pattern_tempo();
        Ok(())
    }

    /// The Link session once a turn: follow the grid it runs on, and
    /// keep its transport told what this studio does.
    pub(crate) fn pump_link(&mut self) {
        let Some(status) = self.link.as_ref().map(|link| link.status()) else {
            return;
        };
        let estimate = ClockEstimate {
            cps: cps_of_bpm(status.bpm),
            cycle: status.cycle,
            running: true,
            positioned: true,
        };
        let parked =
            self.live.is_some() && !self.is_stopping() && self.session.transport().is_stopped();
        if parked {
            self.follow_link_stopped(estimate);
        } else {
            self.steer_to(estimate, Instant::now());
        }
        self.publish_link_playing();
    }

    /// Retime the parked score onto the session's grid, at the same
    /// cadence the playing follow bends. `steer_to` declines a stopped
    /// transport, and rightly so; a parked grid can still be moved
    /// without a sound.
    fn follow_link_stopped(&mut self, estimate: ClockEstimate) {
        let Some(live) = self.live.as_ref() else {
            return;
        };
        let now = live.device.clock_seconds();
        let cycle_now = self.session.cycle_at_time(now);
        let step = self
            .follower
            .read(estimate, cycle_now, self.session.cps(), Instant::now());
        if let Some((midi_clock::Steer::To { cps, cycle }, _)) = step {
            self.session.retime(now, cps, cycle);
        }
    }

    /// Tell the session this studio started or stopped, once per change.
    /// A start the session itself asked for echoes back as the same
    /// decision one timestamp newer, which the protocol already handles.
    fn publish_link_playing(&mut self) {
        let playing = self
            .live
            .as_ref()
            .is_some_and(|live| live.draining.is_none())
            && !self.session.transport().is_stopped();
        if self.link_playing_sent == Some(playing) {
            return;
        }
        self.link_playing_sent = Some(playing);
        if let Some(link) = self.link.as_ref() {
            link.set_playing(playing);
        }
    }

    /// Tell the session the tempo an evaluation set, when it set one.
    /// `sets_before` is the session's count of tempo sets from before the
    /// evaluation ran.
    pub(crate) fn publish_link_tempo(&mut self, sets_before: u64) {
        if let Some(link) = self.link.as_ref()
            && self.session.publish_score_tempo(link, sets_before)
        {
            // The session takes the tempo within a moment. A follow before
            // that would pull the score back.
            self.clock_followed_at = Instant::now();
        }
    }
}
