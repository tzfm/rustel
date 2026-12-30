//! A prepared response can wait across many scheduling windows. Only an
//! activating send can take it from the pool and change the shared return.

use crate::ReverbControls;
use crate::assets::SampleChannel;
use crate::live_control::Ramp;
use crate::reverb::{IrParams, OrbitReverb, REVERB_BLOCK, ReverbParams};

/// The room chosen at activation for a positive live send with a resolved IR.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveIrSelection {
    pub generation: u64,
    pub orbit: u8,
    pub chain: Option<u64>,
    pub ir: IrParams,
    pub result: LiveIrResult,
    pub reason: Option<LiveIrFallback>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveIrResult {
    Custom,
    Generated,
    Dry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveIrFallback {
    MissingSample,
    ReplacedSample,
    NotReady,
}

pub(crate) const ROOM_LIMIT: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Destination {
    Orbit(u8),
    Chain(u64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct IrKey {
    pub destination: Destination,
    pub identity: u64,
    pub params: ReverbParams,
}

impl IrKey {
    pub fn new(destination: Destination, identity: u64, send: ReverbControls) -> Self {
        Self {
            destination,
            identity,
            params: send.response_params(),
        }
    }
}

pub(crate) struct PreparedIr {
    pub key: IrKey,
    pub room: Box<OrbitReverb>,
}

#[derive(Default)]
pub(crate) struct IrPool {
    idle: Vec<PreparedIr>,
    selections: Vec<LiveIrSelection>,
    changes: Vec<RoomChange>,
    deferred: Vec<DeferredRoom>,
    end: u64,
    pub frame: u64,
}

impl IrPool {
    pub fn prepare(&mut self) {
        self.idle.reserve(ROOM_LIMIT);
        self.selections.reserve(64);
        // One choice per new voice, plus an entire queue of delayed
        // sends. Those sends can outlive the voice that fed the line.
        self.changes.reserve(2 * crate::MAX_ACTIVE_VOICES);
        self.deferred.reserve(crate::MAX_ACTIVE_VOICES);
    }

    pub fn receive(&mut self, channel: &SampleChannel) {
        // Each shipped box keeps its producer reservation until returned.
        // Moving one between the pool and a bus always fits that reservation.
        for prepared in channel.ir_installs.drain_available() {
            self.idle.push(prepared);
        }
    }

    pub fn clear_deferred(&mut self) {
        self.deferred.clear();
    }

    pub fn begin_segment(
        &mut self,
        frame: u64,
        end: u64,
        mut resume: impl FnMut(&mut Self, DeferredRoom) -> Option<()>,
    ) {
        self.frame = frame;
        self.end = end;
        self.changes.clear();
        if !self.deferred.is_empty() {
            let mut waiting = std::mem::take(&mut self.deferred);
            waiting.retain(|pending| resume(self, *pending).is_some());
            self.deferred = waiting;
        }
    }

    pub fn finish(&mut self, channel: &SampleChannel) {
        if channel
            .ir_pressure
            .swap(false, std::sync::atomic::Ordering::Acquire)
            && let Some(at) = self
                .idle
                .iter()
                .position(|room| !self.deferred.iter().any(|p| p.change.key == Some(room.key)))
            && channel.ir_returns.len() < channel.ir_returns.capacity()
            && let Err(room) = channel.ir_returns.push(self.idle.remove(at))
        {
            self.idle.push(room);
        }
        for selection in self.selections.drain(..) {
            let _ = channel.ir_selections.push(selection);
        }
    }

    fn report(&mut self, selection: LiveIrSelection) {
        if self.selections.len() < self.selections.capacity() {
            self.selections.push(selection);
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct RoomSend {
    pub controls: ReverbControls,
    pub generation: u64,
    pub orbit: u8,
    pub expected: u64,
    pub identity: Option<u64>,
    pub rate: u32,
    pub frame: u64,
    pub owner: u64,
    pub source_frame: u64,
}

#[derive(Clone, Copy)]
struct RoomChange {
    frame: u64,
    rate: u32,
    slot: usize,
    key: Option<IrKey>,
    next: Option<usize>,
}

/// A graph can start a segment or more before its send arrives. Keep
/// these choices separate from the indices valid for just one segment.
#[derive(Clone, Copy)]
pub(crate) struct DeferredRoom {
    pub owner: u64,
    pub source_frame: u64,
    pub chain: Option<u64>,
    change: RoomChange,
    selection: Option<LiveIrSelection>,
}

impl DeferredRoom {
    pub fn slot(&self) -> usize {
        self.change.slot
    }

    pub fn resume(self, pool: &mut IrPool, room: &mut LiveRoom) -> Option<()> {
        if self.change.frame >= pool.end {
            return Some(());
        }
        if self.change.frame >= pool.frame {
            room.schedule(pool, self.change);
            if let Some(selection) = self.selection {
                pool.report(selection);
            }
        }
        None
    }
}

/// The generated room stays installed for fallback. A switch sends silence
/// into one outgoing room for the existing declick interval.
#[derive(Default)]
pub(crate) struct LiveRoom {
    active: Option<PreparedIr>,
    leaving: Option<PreparedIr>,
    fade: Ramp,
    pending: Option<usize>,
}

impl LiveRoom {
    pub fn reset(&mut self, pool: &mut IrPool) {
        for mut old in [self.active.take(), self.leaving.take()]
            .into_iter()
            .flatten()
        {
            old.room.reset();
            pool.idle.push(old);
        }
        self.fade = Ramp::default();
        self.pending = None;
    }

    pub fn active(&self) -> bool {
        self.active.is_some() || self.pending.is_some()
    }

    pub fn rings(&self) -> bool {
        self.pending.is_some()
            || self.fade.is_moving()
            || self.active.as_ref().is_some_and(|ir| ir.room.rings())
    }

    pub fn activate(
        &mut self,
        pool: &mut IrPool,
        send: RoomSend,
        chain: Option<u64>,
        available: bool,
        slot: usize,
    ) -> bool {
        let destination = chain.map_or(Destination::Orbit(send.orbit), Destination::Chain);
        let key = send
            .identity
            .filter(|&body| body == send.expected)
            .map(|body| IrKey::new(destination, body, send.controls));
        let fallback = if send.controls.ir.is_some() && !available && chain.is_none() {
            let controls = ReverbControls {
                ir: None,
                ..send.controls
            };
            Some(IrKey::new(destination, 0, controls))
        } else {
            None
        };
        let ready = key
            .filter(|&wanted| self.has(pool, wanted))
            .or_else(|| fallback.filter(|&wanted| self.has(pool, wanted)));
        let staged = ready.is_some();
        if !staged && !available && chain.is_some() {
            return false;
        }
        let selection = send.controls.ir.map(|ir| {
            let (result, reason) = if staged && ready == key {
                (LiveIrResult::Custom, None)
            } else {
                let reason = if send.identity.is_none() || send.expected == 0 {
                    LiveIrFallback::MissingSample
                } else if send.identity != Some(send.expected) {
                    LiveIrFallback::ReplacedSample
                } else {
                    LiveIrFallback::NotReady
                };
                let result = if staged || available {
                    LiveIrResult::Generated
                } else {
                    LiveIrResult::Dry
                };
                (result, Some(reason))
            };
            LiveIrSelection {
                generation: send.generation,
                orbit: send.orbit,
                chain,
                ir,
                result,
                reason,
            }
        });
        if staged
            || (available
                && (send.frame >= pool.end
                    || self.active()
                    || self.leaving.is_some()
                    || pool.idle.iter().any(|ir| ir.key.destination == destination)))
        {
            let change = RoomChange {
                frame: send.frame,
                rate: send.rate,
                slot,
                key: ready,
                next: None,
            };
            if send.frame >= pool.end {
                // Never send a note through the wrong room on overflow.
                if pool.deferred.len() == pool.deferred.capacity() {
                    if chain.is_none()
                        && let Some(mut choice) = selection
                    {
                        choice.result = LiveIrResult::Dry;
                        choice.reason = Some(LiveIrFallback::NotReady);
                        pool.report(choice);
                    }
                    return false;
                }
                pool.deferred.push(DeferredRoom {
                    owner: send.owner,
                    source_frame: send.source_frame,
                    chain,
                    change,
                    selection,
                });
                return true;
            }
            self.schedule(pool, change);
        }
        if let Some(selection) = selection {
            pool.report(selection);
        }
        staged || available
    }

    // Admission order need not be chronological. At a shared frame the
    // last send wins, just as it does for the other controls of the bus.
    fn schedule(&mut self, pool: &mut IrPool, mut change: RoomChange) {
        let mut previous = None;
        let mut next = self.pending;
        while let Some(i) = next {
            let held = pool.changes[i];
            if held.frame == change.frame {
                pool.changes[i].key = change.key;
                return;
            }
            if held.frame > change.frame {
                break;
            }
            previous = next;
            next = held.next;
        }
        change.next = next;
        let index = pool.changes.len();
        if let Some(i) = previous {
            pool.changes[i].next = Some(index);
        } else {
            self.pending = Some(index);
        }
        pool.changes.push(change);
    }

    fn has(&self, pool: &IrPool, key: IrKey) -> bool {
        self.active.as_ref().is_some_and(|ir| ir.key == key)
            || self.leaving.as_ref().is_some_and(|ir| ir.key == key)
            || pool.idle.iter().any(|ir| ir.key == key)
    }

    /// Take only an exact match. The same room keeps its input history
    /// across retriggers, including a retrigger during its fade.
    fn select(
        &mut self,
        pool: &mut IrPool,
        key: Option<IrKey>,
        mut generated: Option<&mut OrbitReverb>,
        rate: u32,
        frame: u64,
        slot: usize,
    ) {
        let next = key.and_then(|key| {
            if self.leaving.as_ref().is_some_and(|ir| ir.key == key) {
                return self.leaving.take();
            }
            let at = pool.idle.iter().position(|ir| ir.key == key)?;
            let mut ir = pool.idle.remove(at);
            ir.room
                .start_segment(frame, slot, (frame - pool.frame) as usize);
            Some(ir)
        });
        if let Some(mut old) = self.leaving.take() {
            old.room.reset();
            pool.idle.push(old);
        } else if next.is_some()
            && self.fade.is_moving()
            && self.active.is_some()
            && let Some(room) = generated.as_deref_mut()
        {
            room.reset();
        }
        if next.is_none()
            && let Some(room) = generated.as_deref_mut()
            && !room.rings()
        {
            room.reset();
            room.start_segment(frame, slot, (frame - pool.frame) as usize);
        }
        self.leaving = std::mem::replace(&mut self.active, next);
        self.fade = Ramp::new(0, 0.0);
        if self.leaving.is_some() || generated.is_some_and(|room| room.rings()) {
            self.fade.declick_from(Ramp::new(0, 1.0), rate);
        }
    }

    pub fn process(
        &mut self,
        pool: &mut IrPool,
        mut generated: Option<&mut OrbitReverb>,
        send: &[[f32; REVERB_BLOCK]; 2],
        left: &mut [f32],
        right: &mut [f32],
    ) {
        let mut from = 0;
        while let Some(index) = self.pending {
            let change = pool.changes[index];
            let at = (change.frame - pool.frame) as usize;
            if at >= left.len() {
                break;
            }
            if self.active.as_ref().map(|ir| ir.key) != change.key {
                if from < at {
                    self.render(pool, generated.as_deref_mut(), send, from..at, left, right);
                }
                self.select(
                    pool,
                    change.key,
                    generated.as_deref_mut(),
                    change.rate,
                    change.frame,
                    change.slot,
                );
                from = at;
            }
            self.pending = change.next;
        }
        self.render(pool, generated, send, from..left.len(), left, right);
        debug_assert!(self.pending.is_none() || pool.frame + (left.len() as u64) < pool.end);
    }

    fn render(
        &mut self,
        pool: &mut IrPool,
        mut generated: Option<&mut OrbitReverb>,
        send: &[[f32; REVERB_BLOCK]; 2],
        range: std::ops::Range<usize>,
        left: &mut [f32],
        right: &mut [f32],
    ) {
        // An installed generated room bridges a short host block. Only a
        // split of a full hop should preview its prefix without that delay.
        let full_hop = left.len() == REVERB_BLOCK;
        let frames = range.len();
        let left = &mut left[range.clone()];
        let right = &mut right[range.clone()];
        let split = self.active.is_some() || full_hop;
        let current = self
            .active
            .as_mut()
            .map(|ir| &mut *ir.room)
            .or(generated.as_deref_mut());
        if let Some(room) = current {
            let input = send.each_ref().map(|s| &s[range.clone()]);
            room.process_segment(split, input, left, right);
        }
        if !self.fade.is_moving() {
            return;
        }
        let split = self.leaving.is_some() || full_hop;
        let old = self.leaving.as_mut().map(|ir| &mut *ir.room).or(generated);
        if let Some(room) = old {
            let silence = &[0.0; REVERB_BLOCK][..frames];
            let mut wet = [[0.0; REVERB_BLOCK]; 2];
            let [l, r] = &mut wet;
            room.process_segment(split, [silence; 2], &mut l[..frames], &mut r[..frames]);
            for i in 0..frames {
                let gain = self.fade.next();
                left[i] += l[i] * gain;
                right[i] += r[i] * gain;
            }
            if !self.fade.is_moving() {
                room.reset();
            }
        }
        if !self.fade.is_moving()
            && let Some(old) = self.leaving.take()
        {
            pool.idle.push(old);
        }
    }
}
