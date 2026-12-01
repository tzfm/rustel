//! MIDI pads for scenes: a controller's buttons launch scores.
//!
//! Every MIDI input on the machine is listened to. A pad that has been
//! learnt switches to its scene and evaluates it - the two verbs the strip
//! already has, fired together. Learning is the gesture every musician
//! knows from a DAW: pick the scene, say *learn*, hit the pad.
//!
//! The mapping lives in the set's project file, so it travels with the
//! folder and follows a scene through renames.

use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};

use rustel_midi::input::{InputPorts, MidiEvent, MidiListener};
use serde::{Deserialize, Serialize};

/// One pad: a note on a channel. Stored in the set's project file next to
/// the scene it launches.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Pad {
    pub note: u8,
    pub channel: u8,
}

impl Pad {
    pub fn matches(self, note: u8, channel: u8) -> bool {
        self.note == note && self.channel == channel
    }

    /// A short label for the chip: `c1/10` - note name and channel.
    pub fn label(self) -> String {
        format!(
            "{}/{}",
            rustel_midi::input::note_name(self.note),
            self.channel
        )
    }
}

/// A pad press, as the UI thread sees it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PadPress {
    pub note: u8,
    pub channel: u8,
    pub velocity: u8,
}

/// A knob turned, as the UI thread sees it: the slider's controller.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CcTurn {
    pub controller: u8,
    pub channel: u8,
    pub value: u8,
}

/// How many pad presses wait for the UI. Past this, the oldest press
/// leaves and the newest stay. A busy frame then launches the hits that
/// just arrived, and the ones from the start of the hitch are gone.
const PRESS_QUEUE: usize = 32;

/// How many controller messages wait. Relative knobs and buttons need
/// every message in order. A full queue drops the oldest message.
const CC_QUEUE: usize = 32;

/// A bounded queue shared by the MIDI callback and the UI thread.
///
/// The callback only tries the lock. A busy UI drops that one message
/// and the callback returns. The UI holds the lock to pop one event.
struct MidiQueue<T> {
    events: std::sync::Mutex<std::collections::VecDeque<T>>,
    capacity: usize,
}

impl<T> MidiQueue<T> {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            events: std::sync::Mutex::new(std::collections::VecDeque::with_capacity(capacity)),
            capacity,
        }
    }

    /// Keep `value`. The oldest event leaves once the queue is full.
    fn append(&self, value: T) {
        let Ok(mut events) = self.events.try_lock() else {
            return;
        };
        enqueue(&mut events, self.capacity, value);
    }

    fn try_recv(&self) -> Result<T, TryRecvError> {
        self.events
            .lock()
            .expect("midi queue poisoned")
            .pop_front()
            .ok_or(TryRecvError::Empty)
    }
}

fn enqueue<T>(events: &mut std::collections::VecDeque<T>, capacity: usize, value: T) {
    if events.len() == capacity {
        events.pop_front();
    }
    events.push_back(value);
}

/// Every MIDI input on the machine, funnelled into two bounded queues the
/// draw loop drains. The driver's threads only ever push into them.
pub struct PadListener {
    /// Starts with the first list of ports.
    opener: Option<PadOpener>,
    /// The ports last asked for.
    ports: Vec<String>,
    /// The last request made, and the last one the opener finished.
    requested: u64,
    finished: u64,
    /// How many listeners that request left open.
    listening: usize,
    presses: std::sync::Arc<MidiQueue<PadPress>>,
    /// Controller messages, in order on their own bounded queue.
    turns: std::sync::Arc<MidiQueue<CcTurn>>,
    /// When any message last arrived on any port, in milliseconds since
    /// the UNIX epoch: an activity light, stamped on the driver's thread
    /// with a store and nothing else.
    last_message: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// The last few messages, readable, newest last.
    recent: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<String>>>,
    /// Raised only when a readable line reaches `recent`. The UI compares
    /// this generation on each turn instead of locking and cloning the feed
    /// merely to discover whether a stopped frame needs repainting.
    recent_generation: std::sync::Arc<std::sync::atomic::AtomicU64>,
    observed_recent_generation: u64,
    activity_visible: bool,
    /// The pad that launched last, and when: a physical press reaches the
    /// studio twice when a controller exposes both a hardware port and a
    /// software mirror (Maschine's "Virtual Input"), each carrying the same
    /// NoteOn a few milliseconds apart. Two immediate rewinds back to back
    /// restart the kick mid-decay - the audible "little double". One press
    /// is one launch: an identical pad inside the window is a mirror, not
    /// a musician, and goes no further. Distinct pads, and the same pad
    /// after the window, pass untouched.
    ///
    /// A few slots, not one: two pads hit together arrive as A, B, then
    /// their mirrors A', B' - with one slot B had already replaced A when
    /// A' came, and both mirrors launched.
    last_press: std::sync::Arc<std::sync::Mutex<RecentPresses>>,
    /// HARNESS. Controllers the e2e suite plugs in: counted by
    /// [`Self::open_count`] so a learn can be armed on a machine with no
    /// hardware, and never opened - their messages arrive through
    /// [`Self::harness_message`], the same path a real port's driver
    /// callback takes.
    #[cfg(feature = "harness")]
    harness_ports: Vec<String>,
}

/// The last few pad presses the mirror gate remembers, with when each
/// arrived in milliseconds since the UNIX epoch. Fixed-size: the driver's
/// callback never allocates.
#[derive(Clone, Copy, Debug)]
struct RecentPresses {
    /// `None` until a press fills the slot: an empty slot must never match
    /// (a zeroed one would read as note 0, channel 0, pressed at time 0,
    /// which a monotonic clock that starts at 0 can reach).
    slots: [[Option<(Pad, u64)>; RECENT_PRESSES]; 2],
    /// The oldest slot for each edge. Releases cannot evict presses.
    next: [usize; 2],
}

/// How many distinct pads the mirror gate remembers for each edge.
const RECENT_PRESSES: usize = 8;

impl RecentPresses {
    const fn new() -> Self {
        Self {
            slots: [[None; RECENT_PRESSES]; 2],
            next: [0; 2],
        }
    }

    /// Whether the same pad edge arrived inside the window. A mirror keeps
    /// the original's time, and a new edge takes the oldest slot.
    fn is_mirror(&mut self, pad: Pad, pressed: bool, now: u64) -> bool {
        let edge = usize::from(pressed);
        if self.slots[edge].iter().flatten().any(|(last, at)| {
            now.saturating_sub(*at) <= DOUBLE_PRESS_WINDOW_MILLIS
                && last.matches(pad.note, pad.channel)
        }) {
            return true;
        }
        self.slots[edge][self.next[edge]] = Some((pad, now));
        self.next[edge] = (self.next[edge] + 1) % RECENT_PRESSES;
        false
    }
}

/// Milliseconds on a monotonic clock, for the mirror gate. The wall clock
/// steps - NTP, a laptop waking - and a step backwards would hold the gate
/// shut against the last pad for as long as the step, a step forwards let a
/// mirror through; the gate compares a 40 ms window and needs a clock that
/// only moves one way.
fn gate_millis() -> u64 {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let epoch = *EPOCH.get_or_init(std::time::Instant::now);
    u64::try_from(epoch.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// How long an identical (note, channel) press is treated as the same
/// physical press arriving on another port. A fast drummer re-hits a pad
/// on the order of 80-100 ms; mirrors deliver within a few ms of the
/// original. The window must sit well below the human re-hit floor.
const DOUBLE_PRESS_WINDOW_MILLIS: u64 = 40;

/// How many recent messages the mixer can show.
const RECENT_MESSAGES: usize = 24;

/// One message as a musician reads it.
fn describe(port: &str, event: MidiEvent) -> Option<String> {
    let line = match event {
        MidiEvent::NoteOn {
            channel,
            note,
            velocity,
        } if velocity > 0 => format!(
            "{port} · note {} ({note}) v{velocity} ch{channel}",
            rustel_midi::input::note_name(note),
        ),
        MidiEvent::NoteOn { channel, note, .. } | MidiEvent::NoteOff { channel, note, .. } => {
            format!(
                "{port} · off {} ({note}) ch{channel}",
                rustel_midi::input::note_name(note),
            )
        }
        MidiEvent::ControlChange {
            channel,
            controller,
            value,
        } => format!("{port} · cc{controller} {value} ch{channel}"),
        MidiEvent::ProgramChange { channel, program } => {
            format!("{port} · program {program} ch{channel}")
        }
        MidiEvent::PitchBend { channel, .. } => format!("{port} · bend ch{channel}"),
        MidiEvent::ChannelAftertouch { channel, .. }
        | MidiEvent::PolyAftertouch { channel, .. } => {
            format!("{port} · aftertouch ch{channel}")
        }
        MidiEvent::Start => format!("{port} · start"),
        MidiEvent::Stop => format!("{port} · stop"),
        MidiEvent::Continue => format!("{port} · continue"),
        // A clocked device sends twenty-four of these a beat; the light
        // shows them, the list would drown in them.
        MidiEvent::Clock | MidiEvent::ActiveSensing => return None,
        #[allow(unreachable_patterns)]
        _ => return None,
    };
    Some(line)
}

fn unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

impl Default for PadListener {
    fn default() -> Self {
        Self {
            opener: None,
            ports: Vec::new(),
            requested: 0,
            finished: 0,
            listening: 0,
            presses: std::sync::Arc::new(MidiQueue::with_capacity(PRESS_QUEUE)),
            turns: std::sync::Arc::new(MidiQueue::with_capacity(CC_QUEUE)),
            last_message: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            recent: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::VecDeque::with_capacity(RECENT_MESSAGES),
            )),
            recent_generation: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            observed_recent_generation: 0,
            activity_visible: false,
            last_press: std::sync::Arc::new(std::sync::Mutex::new(RecentPresses::new())),
            #[cfg(feature = "harness")]
            harness_ports: Vec::new(),
        }
    }
}

/// What one port's driver callback holds: the channels it pushes into and
/// the state it stamps. Every port shares the same handles, so the mirror
/// gate sees presses from all of them.
#[derive(Clone)]
struct DriverShared {
    presses: std::sync::Arc<MidiQueue<PadPress>>,
    turns: std::sync::Arc<MidiQueue<CcTurn>>,
    last_message: std::sync::Arc<std::sync::atomic::AtomicU64>,
    recent: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<String>>>,
    recent_generation: std::sync::Arc<std::sync::atomic::AtomicU64>,
    gate: std::sync::Arc<std::sync::Mutex<RecentPresses>>,
}

/// One message from a port's driver thread, exactly as the callback handles
/// it: the activity light, the readable line, a pad press through the
/// mirror gate, a knob turn. The clocks are passed in - the callback gives
/// it the real ones, the tests their own - so the gate's window is tested
/// on the path the driver takes, without sleeping.
fn on_driver_message(
    shared: &DriverShared,
    port: &str,
    event: MidiEvent,
    gate_now: u64,
    wall_now: u64,
) {
    shared
        .last_message
        .store(wall_now, std::sync::atomic::Ordering::Relaxed);
    if let Some(line) = describe(port, event)
        && let Ok(mut recent) = shared.recent.try_lock()
    {
        if recent.len() >= RECENT_MESSAGES {
            recent.pop_front();
        }
        recent.push_back(line);
        shared
            .recent_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    match event {
        MidiEvent::NoteOn {
            channel,
            note,
            velocity,
        } if velocity > 0 => {
            // The mirror gate: one physical press must be one launch,
            // whatever delivered it. An identical pad inside the window is
            // the same press arriving on another port (a Maschine's Virtual
            // Input beside its hardware port), not a second hit. Checked and
            // recorded under one lock whose critical section is a compare
            // and a store. A poisoned lock admits the press: failing closed
            // to a double beats failing closed to a dead pad.
            let mirror = shared
                .gate
                .lock()
                .is_ok_and(|mut gate| gate.is_mirror(Pad { note, channel }, true, gate_now));
            if !mirror {
                shared.presses.append(PadPress {
                    note,
                    channel,
                    velocity,
                });
            }
        }
        MidiEvent::ControlChange {
            channel,
            controller,
            value,
        } => {
            shared.turns.append(CcTurn {
                controller,
                channel,
                value,
            });
        }
        // A note's ending, a real note-off or the zero-velocity note-on
        // many devices send for one, goes on as a press at velocity 0: a
        // button that latches - the Maschine's transport in MIDI mode -
        // says its second press as a note-off, and the studio's clock for
        // held notes tells that press from a hand's release. Both endings
        // share a release edge, so the gate drops their mirrored copies
        // without hiding a later press.
        MidiEvent::NoteOff { channel, note, .. }
        | MidiEvent::NoteOn {
            channel,
            note,
            velocity: 0,
        } => {
            let mirror = shared
                .gate
                .lock()
                .is_ok_and(|mut gate| gate.is_mirror(Pad { note, channel }, false, gate_now));
            if !mirror {
                shared.presses.append(PadPress {
                    note,
                    channel,
                    velocity: 0,
                });
            }
        }
        _ => {}
    }
}

/// A port by its name, and by its place among the ports of that name.
type PortKey = (String, usize);

/// The open listeners, and the list of ports they were opened for.
struct OpenPorts<L> {
    ports: Vec<String>,
    open: Vec<(PortKey, L)>,
}

impl<L> OpenPorts<L> {
    /// Listen to exactly `ports`, and leave open what already is. Returns the
    /// ports that `open` could not open.
    fn sync(
        &mut self,
        ports: Vec<String>,
        open: &mut impl FnMut(&[PortKey]) -> Vec<Option<L>>,
    ) -> Vec<String> {
        let count = |ports: &[String], name: &String| ports.iter().filter(|p| *p == name).count();
        // Nothing tells which of two equal names left or arrived, so a change
        // in their number opens all of them again.
        self.open
            .retain(|((name, _), _)| count(&self.ports, name) == count(&ports, name));
        let missing: Vec<PortKey> = (ports.iter().enumerate())
            .map(|(index, name)| (name.clone(), count(&ports[..index], name)))
            .filter(|key| !self.open.iter().any(|(open, _)| open == key))
            .collect();
        self.ports = ports;
        if missing.is_empty() {
            return Vec::new();
        }
        let opened = open(&missing);
        let mut failed = Vec::new();
        for (key, listener) in missing.into_iter().zip(opened) {
            match listener {
                Some(listener) => self.open.push((key, listener)),
                None => failed.push(key.0),
            }
        }
        failed
    }
}

/// What the opener did for one request.
struct PadSync {
    request: u64,
    listening: usize,
    failed: Vec<String>,
}

/// The thread that opens, owns and closes the listeners. A platform can take
/// seconds to open a port, and the draw loop must not wait for it. The thread
/// ends when this drops.
struct PadOpener {
    requests: Sender<(u64, Vec<String>)>,
    results: Receiver<PadSync>,
}

impl PadOpener {
    /// Without a thread both channels are closed, which the listener reports
    /// as a failure of every port.
    fn spawn<L: 'static>(
        mut open: impl FnMut(&[PortKey]) -> Vec<Option<L>> + Send + 'static,
    ) -> Self {
        let (requests, incoming) = channel::<(u64, Vec<String>)>();
        let (outgoing, results) = channel();
        let _ = std::thread::Builder::new()
            .name("studio-pads".into())
            .spawn(move || {
                let mut listeners = OpenPorts {
                    ports: Vec::new(),
                    open: Vec::new(),
                };
                while let Ok(first) = incoming.recv() {
                    // Only the newest list still counts.
                    let (request, ports) = incoming.try_iter().last().unwrap_or(first);
                    let failed = listeners.sync(ports, &mut open);
                    let listening = listeners.open.len();
                    let _ = outgoing.send(PadSync {
                        request,
                        listening,
                        failed,
                    });
                }
            });
        Self { requests, results }
    }
}

/// Open the `missing` ports from one listing.
fn open_pads(shared: &DriverShared, missing: &[PortKey]) -> Vec<Option<MidiListener>> {
    let inputs = InputPorts::scan().ok();
    let open = |(name, nth): &PortKey| {
        let (shared, port) = (shared.clone(), name.clone());
        let on_message = move |event| {
            on_driver_message(&shared, &port, event, gate_millis(), unix_millis());
        };
        inputs.as_ref()?.open_pad(name, *nth, on_message).ok()
    };
    missing.iter().map(open).collect()
}

impl PadListener {
    fn driver_shared(&self) -> DriverShared {
        DriverShared {
            presses: std::sync::Arc::clone(&self.presses),
            turns: std::sync::Arc::clone(&self.turns),
            last_message: std::sync::Arc::clone(&self.last_message),
            recent: std::sync::Arc::clone(&self.recent),
            recent_generation: std::sync::Arc::clone(&self.recent_generation),
            gate: std::sync::Arc::clone(&self.last_press),
        }
    }

    /// TEST. A message delivered through the driver callback's own path, at
    /// the gate time `gate_now` (milliseconds on the gate's clock).
    #[cfg(test)]
    pub fn driver_message_for_test(&self, port: &str, event: MidiEvent, gate_now: u64) {
        on_driver_message(&self.driver_shared(), port, event, gate_now, unix_millis());
    }

    /// Ask for a listener on every input port in `ports`, without waiting.
    /// [`Self::poll_sync`] has the result.
    pub fn sync(&mut self, ports: &[String]) {
        if ports == self.ports.as_slice() {
            return;
        }
        self.ports = ports.to_vec();
        self.requested += 1;
        let shared = self.driver_shared();
        let opener = self
            .opener
            .get_or_insert_with(|| PadOpener::spawn(move |missing| open_pads(&shared, missing)));
        // A closed channel shows up in `poll_sync`.
        let _ = opener.requests.send((self.requested, ports.to_vec()));
    }

    /// Whether the opener still works on the last list.
    pub fn is_opening(&self) -> bool {
        self.finished != self.requested
    }

    /// Take the result of a [`Self::sync`] once there is one: the ports that
    /// could not be opened.
    pub fn poll_sync(&mut self) -> Option<Vec<String>> {
        if !self.is_opening() {
            return None;
        }
        match self.opener.as_ref()?.results.try_recv() {
            Ok(sync) => {
                self.finished = sync.request;
                self.listening = sync.listening;
                Some(sync.failed)
            }
            Err(TryRecvError::Empty) => None,
            // The thread is gone. The next new list starts another.
            Err(TryRecvError::Disconnected) => {
                self.opener = None;
                self.finished = self.requested;
                self.listening = 0;
                Some(self.ports.clone())
            }
        }
    }

    pub fn open_count(&self) -> usize {
        self.listening + self.harness_port_count()
    }

    /// The e2e harness's virtual controllers - none without the feature,
    /// so the product counts exactly the ports it opened.
    #[cfg(feature = "harness")]
    fn harness_port_count(&self) -> usize {
        self.harness_ports.len()
    }

    #[cfg(not(feature = "harness"))]
    fn harness_port_count(&self) -> usize {
        0
    }

    /// Whether any port has spoken in the last `within` milliseconds.
    pub fn active_within(&self, within: u64) -> bool {
        let last = self.last_message.load(std::sync::atomic::Ordering::Relaxed);
        last != 0 && unix_millis().saturating_sub(last) <= within
    }

    /// The last few messages, readable, newest last.
    pub fn recent_events(&self) -> Vec<String> {
        self.recent
            .lock()
            .map(|recent| recent.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Whether the mixer's MIDI feed or activity light changed since the
    /// previous UI turn. Driver callbacks only touch atomics and their
    /// bounded queue; this is the handoff that makes a stopped frame dirty.
    pub fn poll_visual_change(&mut self, within: u64) -> bool {
        let generation = self
            .recent_generation
            .load(std::sync::atomic::Ordering::Relaxed);
        let active = self.active_within(within);
        let changed =
            generation != self.observed_recent_generation || active != self.activity_visible;
        self.observed_recent_generation = generation;
        self.activity_visible = active;
        changed
    }

    /// TEST. A message as the driver would leave it.
    #[cfg(test)]
    pub fn record_for_test(&self, port: &str, event: MidiEvent) {
        if let Some(line) = describe(port, event)
            && let Ok(mut recent) = self.recent.lock()
        {
            if recent.len() >= RECENT_MESSAGES {
                recent.pop_front();
            }
            recent.push_back(line);
            self.recent_generation
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// TEST. Stamp activity as a message would.
    #[cfg(test)]
    pub fn stamp_activity_for_test(&self) {
        self.last_message
            .store(unix_millis(), std::sync::atomic::Ordering::Relaxed);
    }

    pub fn try_recv(&self) -> Result<PadPress, TryRecvError> {
        self.presses.try_recv()
    }

    /// The next knob turned, if one has.
    pub fn try_recv_cc(&self) -> Result<CcTurn, TryRecvError> {
        self.turns.try_recv()
    }

    /// TEST. A knob turned, as the driver would report it.
    #[cfg(test)]
    pub fn turn_for_test(&self, turn: CcTurn) {
        self.turns.append(turn);
    }

    /// HARNESS. Plug a virtual controller in, as a USB pad appearing at a
    /// port: nothing is opened, but the studio sees a MIDI input it can
    /// learn from. The controller speaks through [`Self::harness_message`].
    #[cfg(feature = "harness")]
    pub fn attach_harness_port(&mut self, port: &str) {
        self.harness_ports.push(port.to_owned());
    }

    /// HARNESS. One message from a harness-attached controller, through
    /// the driver callback's own path - the mirror gate, the readable
    /// feed, the activity light - exactly as a real port's thread would
    /// deliver it.
    #[cfg(feature = "harness")]
    pub fn harness_message(&self, port: &str, event: MidiEvent) {
        on_driver_message(
            &self.driver_shared(),
            port,
            event,
            gate_millis(),
            unix_millis(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note_on(note: u8) -> MidiEvent {
        MidiEvent::NoteOn {
            channel: 10,
            note,
            velocity: 100,
        }
    }

    fn delivered(listener: &PadListener) -> Vec<u8> {
        std::iter::from_fn(|| listener.try_recv().ok())
            .map(|press| press.note)
            .collect()
    }

    #[test]
    fn each_port_gets_its_own_listener_and_the_others_stay_open() {
        let mut ports = OpenPorts {
            ports: Vec::new(),
            open: Vec::new(),
        };
        let mut sync = |names: &[&str]| {
            let names = names.iter().map(|name| (*name).to_owned()).collect();
            let mut opened = Vec::new();
            let failed = ports.sync(names, &mut |missing: &[PortKey]| {
                opened.extend(missing.iter().map(|(name, nth)| format!("{name} {nth}")));
                let works = |(name, _): &PortKey| (name != "Broken").then_some(());
                missing.iter().map(works).collect()
            });
            (opened, failed, ports.open.len())
        };
        let opened = |names: &[&str], open| {
            let names: Vec<_> = names.iter().map(|name| (*name).to_owned()).collect();
            (names, Vec::<String>::new(), open)
        };

        let first = sync(&["Launchpad Pro", "Launchpad"]);
        assert_eq!(first, opened(&["Launchpad Pro 0", "Launchpad 0"], 2));
        // A port listed before the others does not open them again.
        let hotplug = sync(&["Keys", "Launchpad Pro", "Launchpad"]);
        assert_eq!(hotplug, opened(&["Keys 0"], 3));
        // A second port of one name opens both, and so does its removal.
        let pair = sync(&["Keys", "Keys", "Launchpad"]);
        assert_eq!(pair, opened(&["Keys 0", "Keys 1"], 3));
        assert_eq!(sync(&["Keys", "Launchpad"]), opened(&["Keys 0"], 2));

        let (tried, failed, open) = sync(&["Keys", "Broken"]);
        assert_eq!((tried, open), (vec!["Broken 0".to_owned()], 1));
        assert_eq!(failed, ["Broken"]);
    }

    #[test]
    fn a_slow_port_does_not_hold_up_the_draw_loop() {
        let (release, released) = channel::<()>();
        let mut listener = PadListener {
            opener: Some(PadOpener::spawn(move |missing| {
                let _ = released.recv();
                missing.iter().map(|_| Some(())).collect()
            })),
            ..PadListener::default()
        };
        listener.sync(&["Slow".to_owned()]);
        assert!(listener.is_opening());
        assert_eq!(listener.poll_sync(), None);
        assert_eq!(listener.open_count(), 0);

        release.send(()).expect("the opener waits");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let failed = loop {
            if let Some(failed) = listener.poll_sync() {
                break failed;
            }
            assert!(std::time::Instant::now() < deadline, "no result");
            std::thread::yield_now();
        };
        assert!(failed.is_empty());
        assert!(!listener.is_opening());
        assert_eq!(listener.open_count(), 1);
    }

    /// A note's ending - a real note-off, or the zero-velocity note-on many
    /// devices send for one - goes on as a press at velocity 0, so a
    /// Keybinds row can read a latching button's off-press. The gate
    /// treats an ending as it treats a press: the mirror port's copy of
    /// it dies there, one ending one delivery.
    #[test]
    fn a_notes_ending_is_delivered_once_as_a_press_at_velocity_zero() {
        let listener = PadListener::default();
        listener.driver_message_for_test(
            "pads",
            MidiEvent::NoteOff {
                channel: 10,
                note: 36,
                velocity: 0,
            },
            1_000,
        );
        listener.driver_message_for_test(
            "pads",
            MidiEvent::NoteOn {
                channel: 10,
                note: 36,
                velocity: 0,
            },
            1_001,
        );
        let delivered: Vec<PadPress> = std::iter::from_fn(|| listener.try_recv().ok()).collect();
        assert_eq!(
            delivered,
            vec![PadPress {
                note: 36,
                channel: 10,
                velocity: 0
            }]
        );
    }

    /// Past the window the same pad is a musician hitting it again.
    #[test]
    fn the_same_pad_just_past_the_window_launches_twice() {
        let listener = PadListener::default();
        listener.driver_message_for_test("Maschine", note_on(36), 0);
        listener.driver_message_for_test(
            "Maschine",
            MidiEvent::NoteOff {
                channel: 10,
                note: 36,
                velocity: 0,
            },
            DOUBLE_PRESS_WINDOW_MILLIS + 1,
        );
        listener.driver_message_for_test("Maschine", note_on(36), DOUBLE_PRESS_WINDOW_MILLIS + 2);
        let launches: Vec<u8> = std::iter::from_fn(|| listener.try_recv().ok())
            .filter(|press| press.velocity > 0)
            .map(|press| press.note)
            .collect();
        assert_eq!(launches, vec![36, 36]);
    }

    /// Releases must not evict presses before their mirrored copies arrive.
    #[test]
    fn interleaved_mirrors_of_pressed_and_released_pads_are_dropped() {
        let listener = PadListener::default();
        for (port, start) in [("pads", 0), ("pads mirror", 20)] {
            for note in 36..44 {
                listener.driver_message_for_test(port, note_on(note), start + u64::from(note - 36));
            }
            for note in 36..44 {
                listener.driver_message_for_test(
                    port,
                    MidiEvent::NoteOff {
                        channel: 10,
                        note,
                        velocity: 0,
                    },
                    start + 8 + u64::from(note - 36),
                );
            }
        }
        let delivered: Vec<(u8, u8)> = std::iter::from_fn(|| listener.try_recv().ok())
            .map(|press| (press.note, press.velocity))
            .collect();
        let expected: Vec<(u8, u8)> = (36..44)
            .map(|note| (note, 100))
            .chain((36..44).map(|note| (note, 0)))
            .collect();
        assert_eq!(delivered, expected);
    }

    /// A burst keeps the newest messages in order, within each queue's cap.
    #[test]
    fn a_burst_keeps_the_newest_presses_and_controller_messages() {
        let listener = PadListener::default();
        for note in 0..64u8 {
            listener.driver_message_for_test("pads", note_on(note), u64::from(note) * 100);
        }
        assert_eq!(
            delivered(&listener),
            (64 - PRESS_QUEUE as u8..64).collect::<Vec<_>>()
        );
        for value in 0..100u8 {
            listener.driver_message_for_test(
                "knobs",
                MidiEvent::ControlChange {
                    channel: 1,
                    controller: 7,
                    value,
                },
                0,
            );
        }
        listener.driver_message_for_test(
            "knobs",
            MidiEvent::ControlChange {
                channel: 1,
                controller: 1,
                value: 10,
            },
            0,
        );
        let turns: Vec<CcTurn> = std::iter::from_fn(|| listener.try_recv_cc().ok()).collect();
        let expected: Vec<CcTurn> = (101 - CC_QUEUE as u8..100)
            .map(|value| CcTurn {
                controller: 7,
                channel: 1,
                value,
            })
            .chain([CcTurn {
                controller: 1,
                channel: 1,
                value: 10,
            }])
            .collect();
        assert_eq!(turns, expected);
    }

    /// The gate's memory is bounded and the oldest slot is the one reused:
    /// more distinct pads than slots still all launch, and a mirror of the
    /// newest is still caught.
    #[test]
    fn the_gate_forgets_the_oldest_pad_first() {
        let listener = PadListener::default();
        let pads = RECENT_PRESSES as u8 + 2;
        for note in 0..pads {
            listener.driver_message_for_test("pads", note_on(36 + note), u64::from(note));
        }
        // The newest pad's mirror is dropped; the oldest (evicted) would be
        // taken for a fresh press, which is the bounded memory's one cost.
        listener.driver_message_for_test("pads", note_on(36 + pads - 1), u64::from(pads));
        assert_eq!(
            delivered(&listener).len(),
            RECENT_PRESSES + 2,
            "every distinct pad launched; the mirror did not"
        );
    }

    /// An empty gate slot matches nothing: the very first press of note 0 on
    /// channel 0, at the monotonic clock's time zero, still launches.
    #[test]
    fn an_empty_gate_slot_is_never_a_match() {
        let mut gate = RecentPresses::new();
        let zero = Pad {
            note: 0,
            channel: 0,
        };
        assert!(
            !gate.is_mirror(zero, true, 0),
            "a fresh gate has seen no press"
        );
        assert!(gate.is_mirror(zero, true, 0), "and now it has");
    }

    /// The messages a musician reads: a note with its velocity and channel,
    /// a knob with its value; a clock tick is not a line; the list keeps
    /// only the last few.
    #[test]
    fn recent_messages_read_as_a_musician_reads_them() {
        let listener = PadListener::default();
        listener.record_for_test(
            "MiniLab",
            MidiEvent::NoteOn {
                channel: 1,
                note: 60,
                velocity: 100,
            },
        );
        listener.record_for_test(
            "MiniLab",
            MidiEvent::ControlChange {
                channel: 2,
                controller: 74,
                value: 63,
            },
        );
        listener.record_for_test("MiniLab", MidiEvent::Clock);
        let lines = listener.recent_events();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0], "MiniLab · note c4 (60) v100 ch1");
        assert_eq!(lines[1], "MiniLab · cc74 63 ch2");
        for _ in 0..40 {
            listener.record_for_test("x", MidiEvent::Start);
        }
        assert_eq!(listener.recent_events().len(), RECENT_MESSAGES);
    }

    #[test]
    fn the_ui_observes_each_new_readable_message_once_while_stopped() {
        let mut listener = PadListener::default();
        assert!(!listener.poll_visual_change(1_000));
        listener.record_for_test("MiniLab", MidiEvent::Start);
        assert!(listener.poll_visual_change(1_000));
        assert!(!listener.poll_visual_change(1_000));

        listener.stamp_activity_for_test();
        assert!(listener.poll_visual_change(1_000));
        assert!(!listener.poll_visual_change(1_000));
    }
}
