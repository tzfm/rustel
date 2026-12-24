//! Clock sync over MIDI: ticks out to the hardware on the table, and a
//! follower that keeps the scheduler on a clock coming in.
//!
//! MIDI clock is 24 pulses per beat; with four beats to the cycle
//! that is 96 ticks per cycle. Out, the ticks are scheduled a little ahead
//! on the MIDI sender's own thread, from the scheduler's cycle-to-time
//! mapping, so they carry the engine's timing rather than the interface
//! thread's. In, the ticks are timed as they arrive, the interval smoothed,
//! and the estimate - tempo and cycle position since Start - is what the
//! engine steers the scheduler towards.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustel_midi::MidiMessage;
use rustel_midi::MidiSender;
use rustel_midi::input::{MidiEvent, MidiListener};

use crate::midi_bridge::MAX_OFFSET_SECS;

/// MIDI clock ticks per cycle: 24 per beat, four beats to the cycle.
pub const TICKS_PER_CYCLE: f64 = 96.0;
/// How far ahead ticks are handed to the sender.
const SCHEDULE_AHEAD: Duration = Duration::from_millis(120);
/// The follower stops trusting a clock that has gone quiet this long.
const CLOCK_TIMEOUT: Duration = Duration::from_millis(500);

/// The transport the port has been told, by the Start, Continue and Stop
/// messages this clock sent it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum OutTransport {
    /// No transport message yet. The first play is a Start, wherever the
    /// pattern is.
    #[default]
    Idle,
    /// A Start or a Continue went out last, and no Stop ended it.
    Playing,
    /// A Stop went out after a Start. Playing again resumes the hardware's
    /// own count: Continue from inside the pattern, Start from its top.
    Stopped,
}

impl OutTransport {
    /// The message for the scheduler moving to `playing` at `cycle_now`,
    /// and the state after it. `None` when the transport is already there.
    fn play(&mut self, playing: bool, cycle_now: f64) -> Option<MidiMessage> {
        let message = match (*self, playing) {
            (Self::Playing, true) | (Self::Idle, false) | (Self::Stopped, false) => {
                return None;
            }
            (Self::Playing, false) => MidiMessage::stop(),
            // Picking up from inside the pattern is Continue, so the
            // hardware resumes its own tick count rather than going back
            // to the top. A first start, or one from cycle zero, is Start.
            (Self::Stopped, true) if cycle_now.fract().abs() > 0.0 => MidiMessage::cont(),
            _ => MidiMessage::start(),
        };
        *self = if playing {
            Self::Playing
        } else {
            Self::Stopped
        };
        Some(message)
    }
}

/// Clock out: ticks to one port, Start and Stop with the transport.
pub struct ClockOut {
    sender: MidiSender,
    port: String,
    transport: OutTransport,
    /// The next tick index to schedule, in ticks since cycle zero.
    next_tick: i64,
    scheduled_until: Instant,
    last_offset_secs: f64,
    /// When the last Start, Continue or Stop is due. The next one is never
    /// due before it, so hardware gets them in the order they were made.
    transport_due: Instant,
}

impl ClockOut {
    pub fn open(port: &str) -> Result<Self, String> {
        Ok(Self::with_sender(MidiSender::open_clock(Some(port))?))
    }

    pub fn with_sender(sender: MidiSender) -> Self {
        Self {
            port: sender.port_name().to_owned(),
            sender,
            transport: OutTransport::Idle,
            next_tick: 0,
            scheduled_until: Instant::now(),
            last_offset_secs: 0.0,
            transport_due: Instant::now(),
        }
    }

    pub fn port(&self) -> &str {
        &self.port
    }

    /// Schedule the ticks due before `now + SCHEDULE_AHEAD`. `cycle_now` is
    /// the scheduler's cycle at `now`, `cps` its rate; when `playing` turns
    /// on a Start goes out and the tick count restarts from cycle zero's
    /// grid, when it turns off a Stop goes out.
    pub fn advance(&mut self, playing: bool, cycle_now: f64, cps: f64, now: Instant) {
        self.advance_with_offset(playing, cycle_now, cps, now, 0.0);
    }

    /// Like [`Self::advance`], shifted by `offset_secs` (`-` earlier, `+` later).
    /// Stop goes out at `now`, or right after a delayed Start or Continue
    /// that is still to come.
    pub fn advance_with_offset(
        &mut self,
        playing: bool,
        cycle_now: f64,
        cps: f64,
        now: Instant,
        offset_secs: f64,
    ) {
        let offset_secs = if offset_secs.is_finite() {
            offset_secs.clamp(-MAX_OFFSET_SECS, MAX_OFFSET_SECS)
        } else {
            0.0
        };
        if let Some(message) = self.transport.play(playing, cycle_now) {
            let due = if playing && offset_secs > 0.0 {
                now + Duration::from_secs_f64(offset_secs)
            } else {
                now
            }
            .max(self.transport_due);
            self.transport_due = due;
            let _ = self.sender.send_at(due, message);
            if playing {
                self.next_tick = (cycle_now * TICKS_PER_CYCLE).ceil() as i64;
                self.scheduled_until = now;
                self.last_offset_secs = offset_secs;
            }
        }
        if !playing || !(cps.is_finite() && cps > 0.0) {
            return;
        }
        let horizon = now + SCHEDULE_AHEAD + Duration::from_secs_f64(offset_secs.max(0.0));
        if (offset_secs - self.last_offset_secs).abs() > 1e-9 {
            self.scheduled_until = now;
            self.last_offset_secs = offset_secs;
        }
        if self.scheduled_until >= horizon {
            return;
        }
        let seconds_per_tick = 1.0 / (cps * TICKS_PER_CYCLE);
        let mut batch = Vec::with_capacity(16);
        loop {
            let tick_cycle = self.next_tick as f64 / TICKS_PER_CYCLE;
            let offset = (tick_cycle - cycle_now) / cps + offset_secs;
            let due = if offset >= 0.0 {
                // Very small positive tempos can exceed Duration's range.
                // Clamping is safe here: such ticks remain beyond the horizon.
                now + Duration::from_secs_f64(offset.clamp(0.0, MAX_OFFSET_SECS))
            } else {
                now
            };
            if due > horizon {
                break;
            }
            batch.push((due, MidiMessage::clock()));
            // Extreme tempos can saturate the initial tick index. Keep the
            // increment bounded too; the batch cap still ends the pass.
            self.next_tick = self.next_tick.saturating_add(1);
            if batch.len() >= 64 {
                break;
            }
        }
        if !batch.is_empty() {
            let _ = self.sender.send_batch_at(&batch);
        }
        // Bound the conversion before limiting the batch span to the horizon.
        let batch_span = (seconds_per_tick * 64.0).clamp(0.0, MAX_OFFSET_SECS);
        self.scheduled_until = horizon.min(now + Duration::from_secs_f64(batch_span));
    }
}

impl ClockOut {
    /// Tell the port again that the clock runs, once a clock in opened that
    /// may hear it come back: that clock in missed the Start, and knows this
    /// clock only by its transport. A device that already plays ignores a
    /// Continue.
    pub fn announce(&mut self, now: Instant) {
        // A Start that is still to come announces itself.
        if self.transport == OutTransport::Playing && self.transport_due <= now {
            self.transport_due = now;
            let _ = self.sender.send_at(now, MidiMessage::cont());
        }
    }

    /// End the clock, with a Stop when it was playing, and wait up to
    /// `timeout` for the port to send it. Returns whether it did.
    pub fn close(self, timeout: Duration) -> bool {
        let done = self.sender.completion();
        drop(self);
        let deadline = Instant::now() + timeout;
        while !done.is_finished() {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        true
    }
}

impl Drop for ClockOut {
    fn drop(&mut self) {
        if matches!(self.transport, OutTransport::Playing) {
            self.sender.close_with(MidiMessage::stop());
        }
    }
}

/// Ticks kept for the tempo estimate: two cycles' worth.
const ESTIMATE_TICKS: usize = 192;
/// Fewer ticks than this and there is no tempo to speak of.
const ESTIMATE_MIN_TICKS: usize = 24;

/// The clock's transport, as its Start, Continue and Stop messages set it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Transport {
    /// No transport message yet. Ticks give a tempo but no position, and a
    /// clock that is already going is followed.
    #[default]
    Free,
    /// A Start or a Continue came last.
    Running {
        /// Ticks heard while running since the last Start, from a position
        /// that the clock itself declared. `None` when no Start was heard.
        since_start: Option<u64>,
    },
    /// A Stop came last. A clock that was told to stop is not followed.
    Stopped {
        /// The count at the Stop. A later Continue counts on from it.
        since_start: Option<u64>,
    },
}

impl Transport {
    /// Ticks since the last Start, once a Start was heard.
    fn since_start(self) -> Option<u64> {
        match self {
            Self::Free => None,
            Self::Running { since_start } | Self::Stopped { since_start } => since_start,
        }
    }
}

/// How long after a Start or a Continue went out it still comes back over a
/// loop.
const ECHO_WITHIN: Duration = Duration::from_millis(100);

/// What the follower has heard.
#[derive(Clone, Debug, Default)]
struct Heard {
    transport: Transport,
    /// When the last Start or Continue arrived.
    running_since: Option<Instant>,
    /// When the last ticks arrived. The tempo is the span of this window
    /// over its count - ticks that a sender bunches up cancel out, where
    /// timing each gap would not.
    stamps: std::collections::VecDeque<Instant>,
}

impl Heard {
    fn observe(&mut self, event: MidiEvent, now: Instant) {
        if matches!(event, MidiEvent::Start | MidiEvent::Continue) {
            self.running_since = Some(now);
        }
        match event {
            MidiEvent::Start => {
                self.transport = Transport::Running {
                    since_start: Some(0),
                };
            }
            MidiEvent::Continue => {
                self.transport = Transport::Running {
                    since_start: self.transport.since_start(),
                };
            }
            MidiEvent::Stop => {
                self.transport = Transport::Stopped {
                    since_start: self.transport.since_start(),
                };
            }
            MidiEvent::Clock => {
                // A long silence is a restart, not a slow tempo.
                if let Some(last) = self.stamps.back()
                    && now.duration_since(*last).as_secs_f64() > 0.25
                {
                    self.stamps.clear();
                }
                if self.stamps.len() >= ESTIMATE_TICKS {
                    self.stamps.pop_front();
                }
                self.stamps.push_back(now);
                if let Transport::Running {
                    since_start: Some(ticks),
                } = &mut self.transport
                {
                    *ticks += 1;
                }
            }
            _ => {}
        }
    }

    /// Seconds per tick, over the window.
    fn interval(&self) -> Option<f64> {
        if self.stamps.len() < ESTIMATE_MIN_TICKS {
            return None;
        }
        let first = *self.stamps.front()?;
        let last = *self.stamps.back()?;
        let span = last.duration_since(first).as_secs_f64();
        (span > 0.0).then(|| span / (self.stamps.len() - 1) as f64)
    }

    fn last_tick(&self) -> Option<Instant> {
        self.stamps.back().copied()
    }

    /// Whether the clock that runs is the one `out` sends: its Start or
    /// Continue arrived right after `out` sent one.
    fn is_echo_of(&self, out: &ClockOut) -> bool {
        let Some(heard_at) = self.running_since else {
            return false;
        };
        matches!(self.transport, Transport::Running { .. })
            && out.transport == OutTransport::Playing
            && heard_at
                .checked_duration_since(out.transport_due)
                .is_some_and(|after| after <= ECHO_WITHIN)
    }
}

/// The clock as the engine should follow it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClockEstimate {
    pub cps: f64,
    /// Cycles since the clock's Start, as of the moment asked. Only
    /// meaningful when `positioned`.
    pub cycle: f64,
    /// The clock is going: a Start was heard, or ticks are simply arriving.
    pub running: bool,
    /// A Start was heard, so `cycle` is anchored to a position the clock
    /// declared. Joining a clock that was already running gives a tempo but
    /// no position, and a follower must not jump the score onto a count that
    /// started at an arbitrary moment.
    pub positioned: bool,
}

/// Clock in: a listener on one port, timed as the ticks arrive.
pub struct ClockIn {
    _listener: MidiListener,
    port: String,
    heard: Arc<Mutex<Heard>>,
}

impl ClockIn {
    pub fn open(port: &str) -> Result<Self, String> {
        let heard = Arc::new(Mutex::new(Heard::default()));
        let sink = Arc::clone(&heard);
        let listener = MidiListener::open_clock(Some(port), move |at, event| {
            if matches!(
                event,
                MidiEvent::Clock | MidiEvent::Start | MidiEvent::Continue | MidiEvent::Stop
            ) && let Ok(mut heard) = sink.lock()
            {
                heard.observe(event, at);
            }
        })?;
        Ok(Self {
            port: listener.port_name().to_owned(),
            _listener: listener,
            heard,
        })
    }

    pub fn port(&self) -> &str {
        &self.port
    }

    /// Whether this hears the ticks of `out` come back, over a virtual port
    /// or a device that passes them on. Such a clock takes each bend of the
    /// tempo as its own, so a follower bends without end.
    pub fn is_echo_of(&self, out: &ClockOut) -> bool {
        self.heard.lock().is_ok_and(|heard| heard.is_echo_of(out))
    }

    /// The clock's tempo and position now, once it has been heard.
    pub fn estimate(&self, now: Instant) -> Option<ClockEstimate> {
        let heard = self.heard.lock().ok()?;
        let interval = heard.interval()?;
        let last = heard.last_tick()?;
        if now.duration_since(last) > CLOCK_TIMEOUT {
            return None;
        }
        let since = now.duration_since(last).as_secs_f64() / interval;
        let since_start = heard.transport.since_start();
        Some(ClockEstimate {
            cps: 1.0 / (interval * TICKS_PER_CYCLE),
            cycle: (since_start.unwrap_or(0) as f64 + since.min(1.0)) / TICKS_PER_CYCLE,
            // Ticks with no Start behind them are still a clock to follow;
            // only an explicit Stop rules one out.
            running: !matches!(heard.transport, Transport::Stopped { .. }),
            positioned: since_start.is_some(),
        })
    }
}

/// Beats per minute of a clock, four beats to the cycle.
pub fn bpm(cps: f64) -> f64 {
    cps * 240.0
}

/// How often the follower steers the scheduler.
pub const FOLLOW_INTERVAL: Duration = Duration::from_millis(200);
/// Phase error beyond which the follower jumps rather than bends the tempo.
const JUMP_CYCLES: f64 = 0.25;
/// How far one step bends the tempo towards the clock.
const MAX_BEND: f64 = 0.03;
/// Two tempos this close are the same.
const LOCK_TEMPO: f64 = 0.0005;
/// How far the phase may be off while the scheduler runs at the clock's
/// tempo. A bend goes on past it until the phase agrees, so a phase at this
/// edge does not start and end a bend on each step.
const LOCK_PHASE: f64 = 0.003;
/// A steer that moved this little counts as locked to the interface.
const LOCKED_PHASE: f64 = 0.02;
/// How far the tempo may be off and still count as locked when there is no
/// phase to compare against. Looser than `LOCK_TEMPO` on purpose: a measured
/// MIDI clock jitters by more than 0.05 % from one window to the next, so
/// holding a follower to that would report lock and loss on every pass.
const LOCKED_TEMPO: f64 = 0.02;

/// What the scheduler should do to join an outside clock.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Steer {
    /// Tempo and phase already agree; leave the scheduler alone.
    Hold,
    /// Retime the scheduler onto this tempo and cycle position.
    To { cps: f64, cycle: f64 },
}

/// The signed distance from `actual` to `wanted`, folded into half a cycle:
/// the clock's Start is its cycle zero, and the score's grid need only agree
/// modulo one cycle.
fn phase_error(wanted: f64, actual: f64) -> f64 {
    let mut error = (wanted - actual) % 1.0;
    if error > 0.5 {
        error -= 1.0;
    } else if error < -0.5 {
        error += 1.0;
    }
    error
}

/// Follows an outside clock at a steady pace. The studio and the live command
/// follow with the same arithmetic, and neither has to restate it.
///
/// The device clock moves by one callback at a time, so one reading of the
/// phase is off by up to a callback, a new amount each time. A step that took
/// one reading would bend the tempo forever. It takes the mean of the readings
/// over whole callbacks.
#[derive(Clone, Copy, Debug, Default)]
pub struct Follower {
    stepped_at: Option<Instant>,
    /// The scheduler's cycle in the last reading.
    cycle: f64,
    /// The phase errors since the last step: the first, the sum of how far
    /// each is from it, and their count. Close to half a cycle an error folds
    /// to the other sign, and its distance to the first does not.
    first_error: f64,
    apart: f64,
    readings: u32,
}

impl Follower {
    /// Read where the scheduler is against the clock, on every turn. Once per
    /// [`FOLLOW_INTERVAL`] this gives what the scheduler should do, and
    /// whether that counts as locked. Applying it needs `Session::retime` and
    /// a re-query, which only the caller has.
    pub fn read(
        &mut self,
        estimate: ClockEstimate,
        cycle_now: f64,
        cps_now: f64,
        now: Instant,
    ) -> Option<(Steer, bool)> {
        let error = if estimate.positioned {
            phase_error(estimate.cycle, cycle_now)
        } else {
            0.0
        };
        // The first reading of a callback belongs to the next step.
        let in_new_callback = std::mem::replace(&mut self.cycle, cycle_now) != cycle_now;
        let due = self
            .stepped_at
            .is_none_or(|at| in_new_callback && now.duration_since(at) >= FOLLOW_INTERVAL);
        let apart = phase_error(error, self.first_error);
        if self.readings == 0 || apart.abs() > JUMP_CYCLES {
            // A change this large is a new position of the clock or of the
            // score, and the readings before it say nothing about it.
            (self.first_error, self.apart, self.readings) = (error, 0.0, 1);
        } else if !due {
            self.apart += apart;
            self.readings += 1;
        }
        if !due {
            return None;
        }
        let error = self.first_error + self.apart / f64::from(self.readings);
        *self = Self {
            stepped_at: Some(now),
            cycle: cycle_now,
            ..Self::default()
        };
        Some(steer(estimate, error, cycle_now, cps_now))
    }

    /// Take the next step on the next reading: something else has set the
    /// tempo.
    pub fn hurry(&mut self) {
        self.stepped_at = None;
    }

    /// Read afresh, and take no step for one [`FOLLOW_INTERVAL`]: the clock
    /// was given a tempo at `now`, and runs at it a moment later.
    pub fn hold_off(&mut self, now: Instant) {
        *self = Self {
            stepped_at: Some(now),
            ..Self::default()
        };
    }
}

/// Decide how to join `estimate` from where the scheduler is now, `error`
/// cycles behind it, and whether that counts as locked. Bend the tempo a
/// little while the phase is close, jump when it is far.
fn steer(estimate: ClockEstimate, error: f64, cycle_now: f64, cps_now: f64) -> (Steer, bool) {
    let same_tempo = |cps: f64| (cps / cps_now.max(1e-9) - 1.0).abs() < LOCK_TEMPO;
    // A clock joined mid-run has a tempo but no declared position, so there
    // is no phase to agree with: match its rate and leave the score's own
    // position alone rather than jumping onto a count that began at an
    // arbitrary moment.
    //
    // The deadband here is also what keeps the follow quiet. A measured clock
    // jitters by a fraction of a percent between windows, and retime plus
    // re-query on every one of those would re-trigger onsets that have
    // already sounded - a stutter at the follow interval. Within the band the
    // scheduler is left alone entirely.
    if !estimate.positioned {
        let tempo_off = (estimate.cps / cps_now.max(1e-9) - 1.0).abs();
        if tempo_off < LOCKED_TEMPO {
            return (Steer::Hold, true);
        }
        return (
            Steer::To {
                cps: estimate.cps,
                cycle: cycle_now,
            },
            false,
        );
    }
    if same_tempo(estimate.cps) && error.abs() < LOCK_PHASE {
        return (Steer::Hold, true);
    }
    let locked = error.abs() < LOCKED_PHASE;
    if error.abs() > JUMP_CYCLES {
        let steer = Steer::To {
            cps: estimate.cps,
            cycle: cycle_now + error,
        };
        return (steer, locked);
    }
    let bend = (error * 0.5).clamp(-MAX_BEND, MAX_BEND);
    let cps = if bend.abs() < LOCK_TEMPO {
        estimate.cps
    } else {
        estimate.cps * (1.0 + bend)
    };
    // The bend that runs is still the right one.
    if same_tempo(cps) {
        return (Steer::Hold, locked);
    }
    let steer = Steer::To {
        cps,
        cycle: cycle_now,
    };
    (steer, locked)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ticks out of a virtual port, back in through the follower: the
    /// whole loop, on this machine's MIDI stack. Skipped where a virtual
    /// port cannot be made. WinMM cannot create virtual MIDI ports, so the
    /// test is not compiled on Windows.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn ticks_sent_come_back_as_the_same_tempo() {
        let Ok(sender) = MidiSender::create_virtual("rustel clock test") else {
            eprintln!("no virtual MIDI port here; skipping");
            return;
        };
        let mut out = ClockOut::with_sender(sender);
        std::thread::sleep(Duration::from_millis(200));
        let Ok(input) = ClockIn::open("rustel clock test") else {
            eprintln!("cannot listen to the virtual port; skipping");
            return;
        };
        // 0.5 cps = 120 bpm at 96 ticks per cycle, so a tick is due every
        // 20.8 ms. The loop sleeps 5 ms: a 20 ms sleep can cross two tick
        // boundaries in one iteration, and two ticks with one stamp read as a
        // faster clock. Three seconds is about 144 ticks, inside the 192-tick
        // estimate window, so the mean spans the whole run.
        let start = Instant::now();
        loop {
            let now = Instant::now();
            let elapsed = now.duration_since(start).as_secs_f64();
            if elapsed > 3.0 {
                break;
            }
            out.advance(true, elapsed * 0.5, 0.5, now);
            std::thread::sleep(Duration::from_millis(5));
        }
        let estimate = input
            .estimate(Instant::now())
            .expect("the follower heard ticks");
        assert!(estimate.running);
        // Ten percent. The assertion checks that the sender and the follower
        // agree on ticks per cycle: an error there is a factor of four, and a
        // wrong beat division is a factor of two. It is not a wall-clock
        // precision test: `thread::sleep` drives it.
        assert!(
            (bpm(estimate.cps) - 120.0).abs() < 12.0,
            "{}",
            bpm(estimate.cps)
        );
        // 0.5 cps over the three seconds above, give or take a stall.
        assert!(
            estimate.cycle > 1.2 && estimate.cycle < 1.8,
            "{}",
            estimate.cycle
        );
        out.advance(false, 0.0, 0.5, Instant::now());
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            !input
                .estimate(Instant::now())
                .map(|e| e.running)
                .unwrap_or(false)
        );
    }

    #[test]
    fn the_follower_reads_tempo_and_position_from_ticks() {
        let mut heard = Heard::default();
        let start = Instant::now();
        heard.observe(MidiEvent::Start, start);
        // 120 bpm: 24 ticks a beat, 500 ms a beat, 20.833 ms a tick.
        let tick = Duration::from_micros(20_833);
        for index in 1..=96 {
            heard.observe(MidiEvent::Clock, start + tick * index);
        }
        assert_eq!(
            heard.transport,
            Transport::Running {
                since_start: Some(96)
            }
        );
        let interval = heard.interval().unwrap();
        assert!((interval - 0.020833).abs() < 0.0005, "{interval}");
        let cps = 1.0 / (interval * TICKS_PER_CYCLE);
        assert!((bpm(cps) - 120.0).abs() < 1.5, "{}", bpm(cps));
        heard.observe(MidiEvent::Stop, start + tick * 97);
        assert_eq!(
            heard.transport,
            Transport::Stopped {
                since_start: Some(96)
            }
        );
        // Ticks while stopped do not count, and a Continue counts on from the Stop.
        heard.observe(MidiEvent::Clock, start + tick * 98);
        heard.observe(MidiEvent::Continue, start + tick * 99);
        heard.observe(MidiEvent::Clock, start + tick * 100);
        assert_eq!(
            heard.transport,
            Transport::Running {
                since_start: Some(97)
            }
        );
        // A restart counts from zero again.
        heard.observe(MidiEvent::Start, start + tick * 200);
        assert_eq!(
            heard.transport,
            Transport::Running {
                since_start: Some(0)
            }
        );
    }

    #[test]
    fn a_resume_inside_the_pattern_continues_rather_than_restarts() {
        // The first start on a port is a Start, wherever the pattern is.
        let mut transport = OutTransport::default();
        assert_eq!(
            transport.play(true, 0.0).unwrap().as_slice(),
            MidiMessage::start().as_slice()
        );
        assert_eq!(transport, OutTransport::Playing);
        assert_eq!(transport.play(true, 2.5), None, "still going");
        assert_eq!(
            transport.play(false, 2.5).unwrap().as_slice(),
            MidiMessage::stop().as_slice()
        );
        assert_eq!(transport, OutTransport::Stopped);
        assert_eq!(transport.play(false, 2.5), None, "still stopped");
        // Coming back at cycle zero starts over, and coming back
        // mid-pattern continues.
        assert_eq!(
            transport.play(true, 3.0).unwrap().as_slice(),
            MidiMessage::start().as_slice()
        );
        transport.play(false, 2.5).unwrap();
        assert_eq!(
            transport.play(true, 2.5).unwrap().as_slice(),
            MidiMessage::cont().as_slice()
        );
        // A port that never started also says Start from mid-pattern, not
        // Continue.
        assert_eq!(
            OutTransport::Idle.play(true, 2.5).unwrap().as_slice(),
            MidiMessage::start().as_slice()
        );
        // The three are distinct bytes, or the assertions above prove nothing.
        assert_ne!(
            MidiMessage::cont().as_slice(),
            MidiMessage::start().as_slice()
        );
        assert_ne!(
            MidiMessage::stop().as_slice(),
            MidiMessage::start().as_slice()
        );
    }

    /// A clock out over a capture port, so `advance`'s arithmetic can be
    /// driven without hardware: the sender is the real one, only the wire is
    /// recorded. What these tests are after is the arithmetic, not the port.
    fn captured_clock(name: &str) -> (ClockOut, rustel_midi::CapturePort) {
        let capture = rustel_midi::CapturePort::new();
        let sender = MidiSender::with_port(Box::new(capture.clone()), name.to_owned());
        (ClockOut::with_sender(sender), capture)
    }

    /// Wait for the worker to have sent `count` messages, with the same
    /// patience the bridge's tests give an asynchronous sender.
    fn wait_for_messages(capture: &rustel_midi::CapturePort, count: usize) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while capture.messages().len() < count {
            assert!(Instant::now() < deadline, "MIDI capture timed out");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// The clock ticks among what was captured; everything else is transport.
    fn clock_ticks(capture: &rustel_midi::CapturePort) -> usize {
        capture
            .messages()
            .iter()
            .filter(|(_, bytes)| bytes.as_slice() == MidiMessage::clock().as_slice())
            .count()
    }

    /// A tempo small enough to put the next tick past every `Duration` there
    /// is must schedule nothing rather than panic computing when. The score's
    /// setCps accepts any finite rate above zero, so the clock-out arithmetic
    /// meets 1e-25 (next tick due ~1e23 s out) and 1e-300 as live inputs.
    #[test]
    fn an_absurdly_slow_tempo_schedules_no_ticks_rather_than_panicking() {
        // 5e-324 (the smallest subnormal) overflows the intermediates to
        // infinity, which the clamp must bring back too.
        for cps in [1e-25, 1e-300, f64::from_bits(1)] {
            let (mut out, capture) = captured_clock("absurdly slow");
            // Half a cycle and a hair, so the next grid tick is a hundredth of
            // a cycle out: at these tempos that is far past the horizon - and,
            // before the clamp, past the `u64` seconds a `Duration` holds.
            let now = Instant::now();
            out.advance(true, 0.50001, cps, now);
            // No tick is queued: the counter still names the first grid tick
            // after the Start, and the scheduled span stays in the lookahead.
            assert_eq!(out.next_tick, 49, "no tick is queued at cps = {cps}");
            assert!(out.scheduled_until <= now + SCHEDULE_AHEAD);
            wait_for_messages(&capture, 1);
            assert_eq!(
                clock_ticks(&capture),
                0,
                "no tick is due within the horizon at cps = {cps}"
            );
        }
    }

    /// A tempo so fast that a tick's span underflows to zero. The whole batch
    /// is due at once and the 64-slot cap ends the pass, from cycle zero and
    /// from a cycle past the i64 tick grid.
    #[test]
    fn an_absurdly_fast_tempo_sends_a_bounded_batch() {
        for cycle_now in [0.0, 1e20] {
            let (mut out, capture) = captured_clock("absurdly fast");
            out.advance(true, cycle_now, 1e30, Instant::now());
            // The Start of the transport change plus one full batch of ticks.
            wait_for_messages(&capture, 65);
            assert_eq!(clock_ticks(&capture), 64, "at cycle {cycle_now}");
        }
    }

    /// The step a follower takes on its first reading.
    fn steer(estimate: ClockEstimate, cycle_now: f64, cps_now: f64) -> (Steer, bool) {
        Follower::default()
            .read(estimate, cycle_now, cps_now, Instant::now())
            .expect("the first reading steps")
    }

    #[test]
    fn the_follower_bends_a_close_phase_and_jumps_a_far_one() {
        let at = |cps: f64, cycle: f64| ClockEstimate {
            cps,
            cycle,
            running: true,
            positioned: true,
        };

        // Already there: hold, and call it locked.
        let (decision, locked) = steer(at(0.5, 4.0), 4.0, 0.5);
        assert_eq!(decision, Steer::Hold);
        assert!(locked);

        // A tenth of a cycle off is close enough to bend: the position stays
        // and the tempo leans towards the clock, capped at MAX_BEND.
        let (decision, locked) = steer(at(0.5, 0.1), 0.0, 0.5);
        match decision {
            Steer::To { cps, cycle } => {
                assert_eq!(cycle, 0.0);
                assert!((cps - 0.5 * 1.03).abs() < 1e-9, "{cps}");
            }
            Steer::Hold => panic!("a tenth of a cycle off is not locked"),
        }
        assert!(!locked, "a tenth of a cycle is outside the locked window");

        // Four tenths off is past the jump threshold: take the clock's
        // position outright, at the clock's own tempo.
        let (decision, _) = steer(at(0.5, 0.4), 0.0, 0.5);
        match decision {
            Steer::To { cps, cycle } => {
                assert_eq!(cps, 0.5);
                assert!((cycle - 0.4).abs() < 1e-9, "{cycle}");
            }
            Steer::Hold => panic!("four tenths of a cycle off must move"),
        }

        // The phase folds modulo one cycle, so a clock nine cycles ahead of
        // the score bends exactly like one a tenth ahead.
        let (far, _) = steer(at(0.5, 9.1), 9.0, 0.5);
        let (near, _) = steer(at(0.5, 0.1), 0.0, 0.5);
        match (far, near) {
            (Steer::To { cps: a, .. }, Steer::To { cps: b, .. }) => {
                assert_eq!(a, b, "the same phase error bends the same");
            }
            _ => panic!("both should bend"),
        }
    }

    /// The device clock moves by one callback at a time. The follower sees
    /// past those steps: it ends on the tempo of the clock, and then leaves
    /// the scheduler alone.
    #[test]
    fn a_device_clock_in_callbacks_ends_on_the_clock_s_own_tempo() {
        for buffer in [480_u32, 1024, 4096] {
            let callback = f64::from(buffer) / 48_000.0;
            let start = Instant::now();
            let mut follower = Follower::default();
            // The scheduler: its cycle at a device time, and its tempo.
            let (mut device, mut cycle, mut cps) = (0.0, 0.004, 0.5);
            let mut last_step = 0.0;
            for turn in 0..30_000 {
                let at = f64::from(turn) * 0.002;
                let device_now = (at / callback).floor() * callback;
                let cycle_now = cycle + (device_now - device) * cps;
                let estimate = ClockEstimate {
                    cps: 0.5,
                    cycle: at * 0.5,
                    running: true,
                    positioned: true,
                };
                let now = start + Duration::from_secs_f64(at);
                if let Some((Steer::To { cps: to, cycle: on }, _)) =
                    follower.read(estimate, cycle_now, cps, now)
                {
                    (device, cycle, cps, last_step) = (device_now, on, to, at);
                }
            }
            assert_eq!(cps, 0.5, "{buffer} frames");
            assert!(last_step < 20.0, "{buffer} frames: a step at {last_step} s");
        }
    }

    /// Joining a clock that is already running is the ordinary case: the
    /// master was playing before rustel started listening, so no Start was
    /// ever heard. There is a tempo to follow and no position to agree with.
    #[test]
    fn a_clock_joined_mid_run_is_followed_on_tempo_alone() {
        let mut heard = Heard::default();
        let start = Instant::now();
        // 120 bpm: 24 ticks a beat, 20.833 ms a tick.
        let tick = Duration::from_micros(20_833);
        for index in 1..=48 {
            heard.observe(MidiEvent::Clock, start + tick * index);
        }
        assert_eq!(heard.transport, Transport::Free, "no Start was heard");
        assert!(heard.interval().is_some(), "the tempo is still measurable");

        let estimate = ClockEstimate {
            cps: 0.5,
            cycle: 3.0,
            running: true,
            positioned: false,
        };
        // The score keeps its own position and takes the clock's tempo
        // outright, rather than bending towards a phase nobody declared.
        let (decision, locked) = steer(estimate, 7.25, 2.0);
        assert_eq!(
            decision,
            Steer::To {
                cps: 0.5,
                cycle: 7.25
            }
        );
        assert!(!locked);
        // Once the tempo agrees it holds, and that counts as locked.
        let (decision, locked) = steer(estimate, 7.25, 0.5);
        assert_eq!(decision, Steer::Hold);
        assert!(locked);
        // So does a tempo a measured clock's jitter away: holding here is what
        // stops every follow from re-querying, and re-triggering onsets that
        // have already sounded.
        let (decision, locked) = steer(estimate, 7.25, 0.505);
        assert_eq!(decision, Steer::Hold);
        assert!(locked);

        // An explicit Stop rules the clock out. Silence before any Start does
        // not, which is what makes joining a running clock work at all.
        heard.observe(MidiEvent::Stop, start + tick * 49);
        assert_eq!(heard.transport, Transport::Stopped { since_start: None });
        heard.observe(MidiEvent::Start, start + tick * 50);
        assert_eq!(
            heard.transport,
            Transport::Running {
                since_start: Some(0)
            }
        );
    }

    /// A clock in on the same loop as the clock out hears the Start it was
    /// just sent. A master that runs since before, or that starts later, is
    /// not that clock.
    #[test]
    fn a_clock_in_knows_the_clock_out_it_hears_back() {
        let (mut out, _capture) = captured_clock("loop");
        let mut heard = Heard::default();
        let now = Instant::now();
        heard.observe(MidiEvent::Start, now);
        assert!(!heard.is_echo_of(&out), "nothing was sent yet");
        let sent = now + Duration::from_secs(1);
        out.advance(true, 0.0, 0.5, sent);
        assert!(!heard.is_echo_of(&out), "a master runs since before");
        heard.observe(MidiEvent::Start, sent + Duration::from_millis(3));
        assert!(heard.is_echo_of(&out));
        heard.observe(MidiEvent::Start, sent + Duration::from_secs(1));
        assert!(!heard.is_echo_of(&out), "a master started later");
    }

    /// A clock in that opens while the clock out runs never hears its Start.
    #[test]
    fn a_clock_in_that_opens_late_knows_the_clock_out_too() {
        let (mut out, capture) = captured_clock("loop");
        let start = Instant::now();
        out.announce(start);
        // So slow that no tick comes between the two messages.
        out.advance(true, 0.50001, 1e-300, start);
        let opened = start + Duration::from_millis(500);
        let mut heard = Heard::default();
        out.announce(opened);
        assert!(!heard.is_echo_of(&out), "a master hears nothing of it");
        wait_for_messages(&capture, 2);
        let sent: Vec<_> = capture
            .messages()
            .into_iter()
            .map(|(_, bytes)| bytes)
            .collect();
        assert_eq!(
            sent,
            [MidiMessage::start(), MidiMessage::cont()].map(|message| message.as_slice().to_vec())
        );
        heard.observe(MidiEvent::Continue, opened + Duration::from_millis(3));
        assert!(heard.is_echo_of(&out));
    }

    #[test]
    fn clock_out_applies_offsets_and_handles_live_changes() {
        #[derive(Clone, Default)]
        struct ScheduledPort(Arc<Mutex<Vec<rustel_midi::CapturedMessage>>>);
        impl rustel_midi::MidiPort for ScheduledPort {
            fn send(&mut self, bytes: &[u8]) -> Result<(), String> {
                self.send_scheduled(Instant::now(), bytes)
            }
            fn send_scheduled(&mut self, due: Instant, bytes: &[u8]) -> Result<(), String> {
                self.0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((due, bytes.to_vec()));
                Ok(())
            }
        }
        let open = |name: &str| {
            let cap = ScheduledPort::default();
            let sender = MidiSender::with_port(Box::new(cap.clone()), name.into());
            (ClockOut::with_sender(sender), cap)
        };
        let wait = |cap: &ScheduledPort, n: usize| {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                let msgs = cap.0.lock().unwrap().clone();
                if msgs.len() >= n {
                    return msgs;
                }
                assert!(Instant::now() < deadline, "MIDI capture timed out");
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        // Ticks still arrive after a Stop is asked for, so a count of
        // messages may hold a tick in place of the Stop: wait for the Stop.
        let stopped = |cap: &ScheduledPort| {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                let msgs = cap.0.lock().unwrap().clone();
                if msgs
                    .iter()
                    .any(|(_, bytes)| bytes == MidiMessage::stop().as_slice())
                {
                    return msgs;
                }
                assert!(Instant::now() < deadline, "no Stop on the wire");
                std::thread::sleep(Duration::from_millis(1));
            }
        };

        // Positive (+25 ms): Start and ticks delay together; Stop stays immediate.
        let (mut pos, pos_cap) = open("pos");
        let now = Instant::now();
        pos.advance_with_offset(true, 0.0, 0.5, now, 0.025);
        let sent = wait(&pos_cap, 3);
        assert_eq!(
            sent[0],
            (
                now + Duration::from_millis(25),
                MidiMessage::start().as_slice().to_vec()
            )
        );
        assert_eq!(
            sent[1],
            (
                now + Duration::from_millis(25),
                MidiMessage::clock().as_slice().to_vec()
            )
        );
        let stop_at = Instant::now();
        pos.advance_with_offset(false, 0.1, 0.5, stop_at, 0.025);
        let after = stopped(&pos_cap);
        assert!(
            after
                .iter()
                .any(|(t, b)| *t == stop_at && b == MidiMessage::stop().as_slice())
        );

        // Negative (-25 ms): ticks shift 25 ms earlier; live change adds newly due ticks without duplicates.
        let (mut zero, zero_cap) = open("zero");
        let (mut neg, neg_cap) = open("neg");
        let t0 = Instant::now();
        zero.advance_with_offset(true, -0.05, 0.5, t0, 0.0);
        neg.advance_with_offset(true, -0.05, 0.5, t0, -0.025);
        let z = wait(&zero_cap, 5);
        let n = wait(&neg_cap, 5);
        assert_eq!(n[0].1, MidiMessage::start().as_slice());
        assert!(
            z[4].0
                .duration_since(n[4].0)
                .abs_diff(Duration::from_millis(25))
                < Duration::from_millis(1)
        );

        let before = zero.next_tick;
        zero.advance_with_offset(true, -0.05, 0.5, t0, -0.030);
        assert!(zero.next_tick > before);

        // A clock dropped while playing ends with a Stop on the wire.
        let (mut ending, ending_cap) = open("ending");
        ending.advance(true, 0.0, 0.5, Instant::now());
        drop(ending);
        stopped(&ending_cap);

        // A Stop before a delayed Start is due, then a Start with no delay:
        // the hardware gets the three in order.
        let (mut quick, quick_cap) = open("quick");
        let now = Instant::now();
        quick.advance_with_offset(true, 0.0, 0.5, now, 0.1);
        quick.advance_with_offset(false, 0.0, 0.5, now, 0.1);
        quick.advance_with_offset(true, 0.0, 0.5, now, 0.0);
        let transport = || {
            quick_cap
                .0
                .lock()
                .unwrap()
                .iter()
                .map(|(_, bytes)| bytes.clone())
                .filter(|bytes| bytes != MidiMessage::clock().as_slice())
                .collect::<Vec<_>>()
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        while transport().len() < 3 {
            assert!(Instant::now() < deadline, "MIDI capture timed out");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            transport(),
            [
                MidiMessage::start(),
                MidiMessage::stop(),
                MidiMessage::start()
            ]
            .map(|message| message.as_slice().to_vec())
        );
    }
}
