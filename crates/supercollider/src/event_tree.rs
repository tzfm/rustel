//! Event patterns as a tree, and the runtime that unrolls a tree into notes.
//!
//! A pattern keeps every pattern that it holds, so it plays the same when it plays
//! directly, from a variable, from a `Pdef` and inside another pattern.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use crate::jitlib::JitState;
use crate::pattern::{
    DEFAULT_LEGATO, EventPatternSpec, MAX_CURSOR_STEPS, MAX_PATTERN_EVENTS,
    MAX_PATTERN_STREAM_NODES, MaterializedEvent, PatRng, PatVal, StreamBinOp, StreamCursor,
    ValueStream, change_event_key, event_dur, push_event_notes,
};

/// Beats after which a pattern without an end starts over.
const LOOP_BEATS: f64 = 16.0;
/// Beats that a pattern without an end plays in a list when another one follows.
/// sclang would never come to the other one.
const PART_BEATS: f64 = 4.0;
/// Cap on the length of a lane in beats.
const MAX_LANE_BEATS: f64 = 1_024.0;
/// Cap on the notes of a lane that plays a list or comes to an end.
const MAX_LANE_NOTES: usize = 2_048;
/// Cap on the lanes of one played pattern.
pub(crate) const MAX_PATTERN_LANES: usize = 256;
/// Cap on patterns inside each other, also through the names of `Pdef`s.
const MAX_OPEN_DEPTH: usize = 64;
/// Cap on parts of a list that play nothing, one after the other.
const MAX_EMPTY_PARTS: usize = 64;
/// Cap on the work for one played pattern, in steps of a value stream.
const MAX_FUEL: usize = MAX_PATTERN_EVENTS * MAX_CURSOR_STEPS;
/// What an event, a note or an opened pattern costs of [`MAX_FUEL`].
const EVENT_COST: usize = MAX_PATTERN_EVENTS;
const EPSILON: f64 = 1e-6;
/// How near an event has to come to the end of a `Pfindur` to be its last one.
const TOLERANCE: f64 = 1e-3;

/// What a `Pset`, `Padd`, `Pmul` or `Pstretch` does with its value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyOp {
    Set,
    Add,
    Mul,
    /// Multiply the time to the next event too.
    Stretch,
}

/// A pattern that plays events.
#[derive(Clone, Debug)]
pub enum EventPattern {
    /// `Pbind`, `Pmono` or `PmonoArtic`.
    Bind(EventPatternSpec),
    /// `Pdef(\name)`. The name is looked up when the pattern plays.
    Named(String),
    /// Patterns that play one after the other, one for each value of `order`.
    List { parts: Parts, order: ValueStream },
    /// Patterns that play together, each from its own beat on.
    Par(Vec<(f64, Arc<EventPattern>)>),
    /// `over <> base`.
    Chain {
        base: Arc<EventPattern>,
        over: Arc<EventPattern>,
    },
    /// Changes one key with a value for each event.
    Key {
        key: String,
        op: KeyOp,
        value: ValueStream,
        inner: Arc<EventPattern>,
    },
    /// Ends after `count` events or `beats`, and fills up to a multiple of `quant` beats.
    Limit {
        count: Option<usize>,
        beats: Option<f64>,
        quant: Option<f64>,
        inner: Arc<EventPattern>,
    },
}

/// What a list plays for one value of its order.
#[derive(Clone, Debug)]
pub enum Parts {
    /// The item at the index.
    Items(Vec<Arc<EventPattern>>),
    /// The `Pdef` of the name, or together the `Pdef`s of an array of names.
    Names,
    /// `inner` with one key changed by the value, as in `Paddp`.
    Keyed {
        key: String,
        op: KeyOp,
        inner: Arc<EventPattern>,
    },
}

impl Parts {
    fn pick(&self, value: PatVal) -> Option<Arc<EventPattern>> {
        let named = |name| Arc::new(EventPattern::Named(name));
        Some(match self {
            Self::Items(items) => Arc::clone(items.get(value.as_f64()? as usize)?),
            Self::Names => match value {
                PatVal::Sym(name) => named(name),
                PatVal::Array(names) => Arc::new(EventPattern::Par(
                    names
                        .into_iter()
                        .filter_map(|name| match name {
                            PatVal::Sym(name) => Some((0.0, named(name))),
                            _ => None,
                        })
                        .collect(),
                )),
                _ => return None,
            },
            Self::Keyed { key, op, inner } => Arc::new(EventPattern::Key {
                key: key.clone(),
                op: *op,
                value: ValueStream::Const(value),
                inner: Arc::clone(inner),
            }),
        })
    }
}

impl EventPattern {
    /// A pattern that plays nothing for `beats`.
    pub(crate) fn silence(beats: f64) -> Self {
        Self::Par(vec![(beats, Arc::new(Self::Par(Vec::new())))])
    }

    fn children(&self) -> Vec<&Arc<Self>> {
        match self {
            Self::Bind(_) | Self::Named(_) => Vec::new(),
            Self::List { parts, .. } => match parts {
                Parts::Items(items) => items.iter().collect(),
                Parts::Names => Vec::new(),
                Parts::Keyed { inner, .. } => vec![inner],
            },
            Self::Par(parts) => parts.iter().map(|(_, part)| part).collect(),
            Self::Chain { base, over } => vec![base, over],
            Self::Key { inner, .. } | Self::Limit { inner, .. } => vec![inner],
        }
    }

    pub(crate) fn node_count_capped(&self, limit: usize) -> usize {
        let mut total = match self {
            Self::Bind(spec) => spec.stream_node_count_capped(limit),
            Self::List { order: stream, .. } | Self::Key { value: stream, .. } => {
                stream.node_count_capped(limit)
            }
            _ => 0,
        } + 1;
        for child in self.children() {
            if total >= limit {
                break;
            }
            total += child.node_count_capped(limit - total);
        }
        total.min(limit)
    }

    /// Patterns inside each other. Only for a tree with a checked node count.
    pub(crate) fn depth(&self) -> usize {
        let below = self.children().into_iter().map(|child| child.depth());
        1 + below.max().unwrap_or(0)
    }

    /// True when a part of the pattern is looked up by its name.
    pub(crate) fn uses_names(&self) -> bool {
        match self {
            Self::Named(_)
            | Self::List {
                parts: Parts::Names,
                ..
            } => true,
            _ => self.children().iter().any(|child| child.uses_names()),
        }
    }

    /// The same pattern with `source` for every `Pdef(\name)` in it.
    pub(crate) fn with_source(self: &Arc<Self>, name: &str, source: &Arc<Self>) -> Arc<Self> {
        let sub = |pattern: &Arc<Self>| pattern.with_source(name, source);
        Arc::new(match &**self {
            Self::Named(n) if n == name => return Arc::clone(source),
            Self::Bind(_) | Self::Named(_) => return Arc::clone(self),
            Self::List { parts, order } => Self::List {
                parts: match parts {
                    Parts::Items(items) => Parts::Items(items.iter().map(sub).collect()),
                    Parts::Names => Parts::Names,
                    Parts::Keyed { key, op, inner } => Parts::Keyed {
                        key: key.clone(),
                        op: *op,
                        inner: sub(inner),
                    },
                },
                order: order.clone(),
            },
            Self::Par(parts) => Self::Par(parts.iter().map(|(at, p)| (*at, sub(p))).collect()),
            Self::Chain { base, over } => Self::Chain {
                base: sub(base),
                over: sub(over),
            },
            Self::Key {
                key,
                op,
                value,
                inner,
            } => Self::Key {
                key: key.clone(),
                op: *op,
                value: value.clone(),
                inner: sub(inner),
            },
            Self::Limit {
                count,
                beats,
                quant,
                inner,
            } => Self::Limit {
                count: *count,
                beats: *beats,
                quant: *quant,
                inner: sub(inner),
            },
        })
    }
}

/// Notes that play once, or that start over.
pub(crate) struct Lane {
    pub start_beat: f64,
    pub notes: Vec<MaterializedEvent>,
    /// Beats that one pass takes.
    pub beats: f64,
    pub loops: bool,
    /// The first `Pmono` that plays in it. Lanes with the same one share its synth.
    pub voice: Option<usize>,
    /// Beats after which it starts over when its pattern has no end.
    loop_at: f64,
}

impl Lane {
    fn is_full(&self, at: f64) -> bool {
        self.notes.len() >= MAX_LANE_NOTES || at >= MAX_LANE_BEATS
    }

    fn close(&mut self, at: f64) {
        self.beats = at;
        self.loops = true;
    }

    /// Close the loop of a pattern that goes on, so a `Pmono` holds its last note until the
    /// first one.
    fn close_held(&mut self, at: f64) {
        self.close(at);
        let sounds = |note: &MaterializedEvent| !note.is_rest;
        let first = self.notes.iter().position(sounds);
        let last = self.notes.iter().rposition(sounds);
        if let (Some(first), Some(last)) = (first, last)
            && let (true, Some(legato)) = (self.notes[last].mono, self.notes[last].legato)
            && legato > 1.0
        {
            self.notes[first].retrigger = false;
            let wait = self.notes[first].start_beat;
            let last = &mut self.notes[last];
            last.legato = Some(legato + wait / last.dur_beats);
        }
    }

    /// Fit the notes and the length of the lane to each other.
    fn finish(&mut self) {
        let ends = self.notes.iter().map(|n| n.start_beat + n.dur_beats);
        if !self.loops {
            self.beats = ends.fold(0.0, f64::max);
        }
        self.beats = self.beats.clamp(0.25, MAX_LANE_BEATS);
        let beats = self.beats;
        self.notes.retain(|note| note.start_beat < beats);
        for note in &mut self.notes {
            note.dur_beats = note.dur_beats.min(beats - note.start_beat);
        }
    }
}

/// Unroll a pattern into lanes of notes. `None` when it plays too many patterns together.
///
/// Patterns that play together have a lane each, because each one starts over in its own time.
pub(crate) fn unroll(
    pattern: &Arc<EventPattern>,
    jit: &JitState,
    rng: &mut PatRng,
) -> Option<Vec<Lane>> {
    let mut run = Run {
        jit,
        rng,
        fuel: MAX_FUEL,
        lanes: Vec::new(),
        voices: Vec::new(),
    };
    run.play(pattern, 0.0, LOOP_BEATS, 0);
    if run.lanes.len() > MAX_PATTERN_LANES {
        return None;
    }
    run.lanes.retain(|lane| !lane.notes.is_empty());
    run.lanes.iter_mut().for_each(Lane::finish);
    Some(run.lanes)
}

/// The length of a loop that starts on a grid of `quant` beats.
fn loop_beats(quant: f64) -> f64 {
    if quant > 0.0 && quant <= MAX_LANE_BEATS {
        (LOOP_BEATS / quant - EPSILON).ceil() * quant
    } else {
        LOOP_BEATS
    }
}

/// One `Pmono` or `PmonoArtic` that plays.
struct Voice {
    articulate: bool,
    /// The lane and the notes that sound until the next event changes them.
    held: Option<(usize, Range<usize>)>,
}

struct Run<'a> {
    jit: &'a JitState,
    rng: &'a mut PatRng,
    fuel: usize,
    lanes: Vec<Lane>,
    voices: Vec<Voice>,
}

impl Run<'_> {
    fn play(&mut self, pattern: &Arc<EventPattern>, start_beat: f64, loop_at: f64, depth: usize) {
        if depth >= MAX_OPEN_DEPTH || self.spend(EVENT_COST).is_none() {
            return;
        }
        let jit = self.jit;
        match &**pattern {
            // Nothing joins these patterns, so each one can unroll alone.
            EventPattern::Par(parts) => {
                for (at, part) in parts {
                    self.play(part, start_beat + at, loop_at, depth + 1);
                }
            }
            EventPattern::Named(name) => {
                if let Some(source) = jit.pdefs.get(name) {
                    let loop_at = jit
                        .pdef_quants
                        .get(name)
                        .map_or(loop_at, |q| loop_beats(*q));
                    self.play(source, start_beat, loop_at, depth + 1);
                }
            }
            _ => {
                let lane = self.add_lane(start_beat, loop_at);
                let mut player = self.open(pattern, lane, true, depth);
                let mut now = start_beat;
                while let Some(event) = player.next(&Event::default(), now, self) {
                    self.sound(&event, now);
                    now += event.delta();
                }
            }
        }
    }

    fn add_lane(&mut self, start_beat: f64, loop_at: f64) -> usize {
        self.lanes.push(Lane {
            start_beat,
            notes: Vec::new(),
            beats: 0.0,
            loops: false,
            voice: None,
            loop_at,
        });
        if self.lanes.len() > MAX_PATTERN_LANES {
            self.fuel = 0;
        }
        self.lanes.len() - 1
    }

    fn spend(&mut self, fuel: usize) -> Option<()> {
        let left = self.fuel.checked_sub(fuel);
        self.fuel = left.unwrap_or(0);
        left.map(|_| ())
    }

    fn pull(
        &mut self,
        stream: &mut StreamCursor,
        keys: &HashMap<String, PatVal>,
        now: f64,
    ) -> Option<PatVal> {
        let budget = MAX_CURSOR_STEPS.min(self.fuel);
        let mut left = budget;
        let value = stream.next_budgeted(keys, now, self.rng, &mut left);
        self.fuel -= budget - left;
        value
    }

    /// Add the notes of an event to its lane.
    fn sound(&mut self, event: &Event, now: f64) {
        if event.silent {
            return;
        }
        let lane = &mut self.lanes[event.lane];
        let first = lane.notes.len();
        push_event_notes(
            &event.keys,
            now - lane.start_beat,
            event.room,
            &mut lane.notes,
        );
        let cost = EVENT_COST * (lane.notes.len() - first);
        self.fuel = self.fuel.saturating_sub(cost);
        if let Some(voice) = event.voice
            && lane.notes.len() > first
        {
            self.hold(voice, event.lane, first);
        }
    }

    /// Let the voice of a `Pmono` play the notes from `first` on. Its gate stays open until the
    /// pattern ends. The gate of a `PmonoArtic` closes when `\legato` is less than 1.
    fn hold(&mut self, voice: usize, lane_index: usize, first: usize) {
        let lane = &mut self.lanes[lane_index];
        lane.voice.get_or_insert(voice);
        let voice = &mut self.voices[voice];
        let event = &lane.notes[first];
        let start = lane.start_beat + event.start_beat;
        let end = start + event.dur_beats;
        let legato = event.legato.unwrap_or(DEFAULT_LEGATO);
        let closes = voice.articulate && legato < 1.0;
        let gate_end = if closes {
            start + event.dur_beats * legato
        } else {
            // The gate must still be open when the next note starts.
            end + TOLERANCE
        };
        let is_rest = event.is_rest;
        for note in &mut lane.notes[first..] {
            note.mono = true;
            note.retrigger = false;
        }
        if !is_rest {
            lane.notes[first].retrigger = voice.held.is_none();
            voice.held = Some((lane_index, first..lane.notes.len()));
        } else if voice.held.is_some() {
            // A rest changes nothing, so the note before it goes on.
            lane.notes.truncate(first);
        }
        if let Some((held_lane, notes)) = &voice.held {
            let lane = &mut self.lanes[*held_lane];
            for note in &mut lane.notes[notes.clone()] {
                let start = lane.start_beat + note.start_beat;
                note.dur_beats = note.dur_beats.max(end - start);
                note.legato = Some((gate_end - start) / note.dur_beats);
            }
        }
        if closes {
            voice.held = None;
        }
    }

    /// True when the pattern never ends by itself.
    fn endless(&mut self, pattern: &EventPattern, depth: usize) -> bool {
        if depth >= MAX_OPEN_DEPTH || self.spend(EVENT_COST).is_none() {
            return false;
        }
        let jit = self.jit;
        let depth = depth + 1;
        match pattern {
            EventPattern::Bind(spec) => spec.pairs.iter().all(|(_, stream)| stream.endless()),
            EventPattern::Named(name) => jit
                .pdefs
                .get(name)
                .is_some_and(|source| self.endless(source, depth)),
            EventPattern::List { order, .. } if order.endless() => true,
            EventPattern::List { .. } | EventPattern::Par(_) => {
                let mut parts = pattern.children().into_iter();
                parts.any(|part| self.endless(part, depth))
            }
            EventPattern::Chain { base, over } => {
                self.endless(base, depth) && self.endless(over, depth)
            }
            EventPattern::Key { value, inner, .. } => value.endless() && self.endless(inner, depth),
            EventPattern::Limit {
                count,
                beats,
                inner,
                ..
            } => count.is_none() && beats.is_none() && self.endless(inner, depth),
        }
    }

    /// True when the pattern plays other patterns one after the other or together, so
    /// that it cannot start over between any two events.
    fn has_parts(&mut self, pattern: &EventPattern, depth: usize) -> bool {
        if depth >= MAX_OPEN_DEPTH || self.spend(EVENT_COST).is_none() {
            return false;
        }
        let jit = self.jit;
        let depth = depth + 1;
        match pattern {
            EventPattern::Bind(_) => false,
            EventPattern::Named(name) => jit
                .pdefs
                .get(name)
                .is_some_and(|source| self.has_parts(source, depth)),
            EventPattern::List { .. } | EventPattern::Par(_) => true,
            EventPattern::Chain { base, over } => {
                self.has_parts(base, depth) || self.has_parts(over, depth)
            }
            EventPattern::Key { inner, .. } | EventPattern::Limit { inner, .. } => {
                self.has_parts(inner, depth)
            }
        }
    }

    /// Start to play a pattern. `last` says that nothing follows it and nothing cuts it.
    fn open(
        &mut self,
        pattern: &Arc<EventPattern>,
        lane: usize,
        last: bool,
        depth: usize,
    ) -> Player {
        let player = |node| Player {
            node,
            lane,
            last,
            depth,
        };
        if depth >= MAX_OPEN_DEPTH || self.spend(EVENT_COST).is_none() {
            return player(Node::Par {
                parts: Vec::new(),
                clock: 0.0,
            });
        }
        let jit = self.jit;
        let below = depth + 1;
        player(match &**pattern {
            EventPattern::Bind(spec) => {
                self.spend(spec.stream_node_count_capped(MAX_PATTERN_STREAM_NODES));
                let voice = spec.mono.then(|| {
                    self.voices.push(Voice {
                        articulate: spec.articulate,
                        held: None,
                    });
                    self.voices.len() - 1
                });
                Node::Bind {
                    streams: spec
                        .pairs
                        .iter()
                        .map(|(key, s)| (key.clone(), StreamCursor::new(s.clone(), self.rng)))
                        .collect(),
                    voice,
                    loops: last && self.endless(pattern, depth),
                    count: 0,
                }
            }
            EventPattern::Named(name) => {
                // A name without a pattern plays one silent beat.
                let source = match jit.pdefs.get(name) {
                    Some(source) => Arc::clone(source),
                    None => Arc::new(EventPattern::silence(1.0)),
                };
                if last && let Some(quant) = jit.pdef_quants.get(name) {
                    self.lanes[lane].loop_at = loop_beats(*quant);
                }
                return self.open(&source, lane, last, below);
            }
            EventPattern::List { parts, order } => Node::List {
                parts: parts.clone(),
                order: StreamCursor::new(order.clone(), self.rng),
                single: order.is_single(),
                pass_len: order.pass_len(),
                loops: last && order.endless(),
                picks: 0,
                ahead: None,
                part: None,
                stays: false,
            },
            EventPattern::Par(parts) => Node::Par {
                parts: parts
                    .iter()
                    .map(|(at, part)| (*at, Arc::clone(part), None))
                    .collect(),
                clock: 0.0,
            },
            EventPattern::Chain { base, over } => {
                // One of the two decides where the loop closes: the one with parts, or the base.
                let over_leads = !self.has_parts(base, below) && self.has_parts(over, below);
                let base_last = last && !over_leads && self.endless(over, below);
                let over_last = last && over_leads && self.endless(base, below);
                Node::Chain {
                    base: Box::new(self.open(base, lane, base_last, below)),
                    over: Box::new(self.open(over, lane, over_last, below)),
                    over_leads,
                }
            }
            EventPattern::Key {
                key,
                op,
                value,
                inner,
            } => Node::Key {
                key: key.clone(),
                op: *op,
                inner: Box::new(self.open(inner, lane, last && value.endless(), below)),
                value: StreamCursor::new(value.clone(), self.rng),
            },
            EventPattern::Limit {
                count,
                beats,
                quant,
                inner,
            } => {
                let last = last && count.is_none() && beats.is_none();
                if last && let Some(quant) = quant {
                    self.lanes[lane].loop_at = loop_beats(*quant);
                }
                Node::Limit {
                    count: *count,
                    beats: *beats,
                    quant: *quant,
                    clock: 0.0,
                    inner: Box::new(self.open(inner, lane, last, below)),
                }
            }
        })
    }
}

/// One event on its way through the tree.
#[derive(Clone)]
struct Event {
    keys: HashMap<String, PatVal>,
    /// Beats to the next event, when its keys do not decide them.
    delta: Option<f64>,
    /// The most beats that its notes can last.
    room: f64,
    /// Time in which nothing plays, not even a rest.
    silent: bool,
    voice: Option<usize>,
    lane: usize,
}

impl Default for Event {
    fn default() -> Self {
        Self {
            keys: HashMap::new(),
            delta: None,
            room: f64::INFINITY,
            silent: false,
            voice: None,
            lane: 0,
        }
    }
}

impl Event {
    fn gap(input: &Self, beats: f64) -> Self {
        Self {
            delta: Some(beats),
            silent: true,
            ..input.clone()
        }
    }

    fn delta(&self) -> f64 {
        self.delta.unwrap_or_else(|| event_dur(&self.keys))
    }

    fn change(&mut self, key: &str, op: KeyOp, value: PatVal) {
        let op = match op {
            KeyOp::Set => {
                self.keys.insert(key.to_owned(), value);
                return;
            }
            KeyOp::Add => StreamBinOp::Add,
            KeyOp::Mul | KeyOp::Stretch => StreamBinOp::Mul,
        };
        change_event_key(&mut self.keys, key, op, &value);
    }
}

/// A pattern that plays, with its place in the tree.
struct Player {
    node: Node,
    lane: usize,
    last: bool,
    depth: usize,
}

enum Node {
    Bind {
        streams: Vec<(String, StreamCursor)>,
        voice: Option<usize>,
        loops: bool,
        count: usize,
    },
    List {
        parts: Parts,
        order: StreamCursor,
        /// The order always picks the same pattern.
        single: bool,
        pass_len: usize,
        loops: bool,
        picks: usize,
        /// A pick that is made but does not play yet.
        ahead: Option<PatVal>,
        part: Option<Box<Player>>,
        /// The part has no end, so no other part follows it.
        stays: bool,
    },
    Par {
        parts: Vec<(f64, Arc<EventPattern>, Option<Player>)>,
        clock: f64,
    },
    Chain {
        base: Box<Player>,
        over: Box<Player>,
        over_leads: bool,
    },
    Key {
        key: String,
        op: KeyOp,
        value: StreamCursor,
        inner: Box<Player>,
    },
    Limit {
        count: Option<usize>,
        beats: Option<f64>,
        quant: Option<f64>,
        clock: f64,
        inner: Box<Player>,
    },
}

impl Player {
    /// The event at the beat `now`. `None` ends the pattern.
    fn next(&mut self, input: &Event, now: f64, run: &mut Run) -> Option<Event> {
        match &mut self.node {
            Node::Bind {
                streams,
                voice,
                loops,
                count,
            } => {
                let lane = &mut run.lanes[self.lane];
                let at = now - lane.start_beat;
                if *loops && (at >= lane.loop_at - EPSILON || *count >= MAX_PATTERN_EVENTS) {
                    lane.close_held(at.min(lane.loop_at));
                    return None;
                }
                if !*loops && lane.is_full(at) {
                    return None;
                }
                run.spend(EVENT_COST)?;
                *count += 1;
                let mut event = input.clone();
                for (key, stream) in streams {
                    let value = run.pull(stream, &event.keys, now)?;
                    event.keys.insert(key.clone(), value);
                }
                event.voice = voice.or(event.voice);
                event.lane = self.lane;
                Some(event)
            }
            Node::List {
                parts,
                order,
                single,
                pass_len,
                loops,
                picks,
                ahead,
                part,
                stays,
            } => {
                for _ in 0..MAX_EMPTY_PARTS {
                    if let Some(player) = part {
                        if let Some(event) = player.next(input, now, run) {
                            return Some(event);
                        }
                        *part = None;
                        if *stays {
                            return None;
                        }
                    }
                    let lane = &mut run.lanes[self.lane];
                    let at = now - lane.start_beat;
                    let starts_over = *loops && *picks % *pass_len == 0;
                    if lane.is_full(at) || starts_over && at >= lane.loop_at - EPSILON {
                        if *loops {
                            lane.close(at);
                        }
                        return None;
                    }
                    let loop_at = lane.loop_at;
                    let pick = match ahead.take() {
                        Some(pick) => pick,
                        None => run.pull(order, &input.keys, now)?,
                    };
                    *picks += 1;
                    let mut pattern = parts.pick(pick)?;
                    let mut place = (self.lane, false);
                    if run.endless(&pattern, self.depth) {
                        if !*single {
                            *ahead = run.pull(order, &input.keys, now);
                        }
                        if ahead.is_some() {
                            pattern = Arc::new(EventPattern::Limit {
                                count: None,
                                beats: Some(PART_BEATS),
                                quant: None,
                                inner: pattern,
                            });
                        } else {
                            *stays = true;
                            if self.last {
                                place = (run.add_lane(now, loop_at), true);
                            }
                        }
                    }
                    let (lane, last) = place;
                    *part = Some(Box::new(run.open(&pattern, lane, last, self.depth + 1)));
                }
                None
            }
            Node::Par { parts, clock } => {
                let next_beat = |parts: &[(f64, Arc<EventPattern>, Option<Self>)]| {
                    parts.iter().map(|part| part.0).min_by(f64::total_cmp)
                };
                let due = next_beat(parts)?;
                if due > *clock {
                    let gap = due - std::mem::replace(clock, due);
                    return Some(Event::gap(input, gap));
                }
                let at = parts.iter().position(|part| part.0 == due)?;
                let (beat, pattern, player) = &mut parts[at];
                let player = match player {
                    Some(player) => player,
                    None => {
                        let lane = match self.last {
                            true => run.add_lane(now, run.lanes[self.lane].loop_at),
                            false => self.lane,
                        };
                        player.insert(run.open(pattern, lane, self.last, self.depth + 1))
                    }
                };
                match player.next(input, now, run) {
                    Some(mut event) => {
                        *beat += event.delta();
                        let gap = next_beat(parts)? - due;
                        *clock = due + gap;
                        event.delta = Some(gap);
                        Some(event)
                    }
                    None => {
                        parts.remove(at);
                        let gap = next_beat(parts)? - due;
                        *clock = due + gap;
                        Some(Event::gap(input, gap))
                    }
                }
            }
            Node::Chain {
                base,
                over,
                over_leads,
            } => {
                let event = base.next(input, now, run)?;
                let mut chained = over.next(&event, now, run)?;
                if !*over_leads {
                    chained.lane = event.lane;
                }
                Some(chained)
            }
            Node::Key {
                key,
                op,
                value,
                inner,
            } => {
                let mut event = inner.next(input, now, run)?;
                let value = run.pull(value, &event.keys, now)?;
                if *op == KeyOp::Stretch {
                    let by = value.as_f64()?.max(0.0);
                    event.delta = event.delta.map(|delta| delta * by);
                    event.room *= by;
                }
                event.change(key, *op, value);
                Some(event)
            }
            Node::Limit {
                count,
                beats,
                quant,
                clock,
                inner,
            } => {
                if *count == Some(0) || beats.is_some_and(|beats| beats <= *clock) {
                    return None;
                }
                let Some(mut event) = inner.next(input, now, run) else {
                    *count = Some(0);
                    let quant = quant.filter(|q| *q > 0.0 && q.is_finite())?;
                    let gap = (*clock / quant - EPSILON).ceil() * quant - *clock;
                    return (gap > EPSILON).then(|| Event::gap(input, gap));
                };
                if let Some(count) = count {
                    *count -= 1;
                }
                if let Some(beats) = beats {
                    let left = *beats - *clock;
                    if event.delta() >= left - TOLERANCE {
                        event.delta = Some(left);
                        event.room = event.room.min(left);
                        *count = Some(0);
                    }
                }
                *clock += event.delta();
                Some(event)
            }
        }
    }
}
