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
            params: ReverbParams {
                ir: send.ir,
                size_secs: send.size_secs,
                fade_secs: send.fade_secs,
                lp_start_hz: send.lp_start_hz,
                lp_end_hz: send.lp_end_hz,
            },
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
}

impl IrPool {
    pub fn prepare(&mut self) {
        self.idle.reserve(ROOM_LIMIT);
        self.selections.reserve(64);
    }

    pub fn receive(&mut self, channel: &SampleChannel) {
        // Each shipped box keeps its producer reservation until returned.
        // Moving one between the pool and a bus always fits that reservation.
        for prepared in channel.ir_installs.drain_available() {
            self.idle.push(prepared);
        }
    }

    pub fn finish(&mut self, channel: &SampleChannel) {
        if channel
            .ir_pressure
            .swap(false, std::sync::atomic::Ordering::Acquire)
            && !self.idle.is_empty()
            && channel.ir_returns.len() < channel.ir_returns.capacity()
            && let Err(room) = channel.ir_returns.push(self.idle.remove(0))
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
}

/// The generated room stays installed for fallback. A switch sends silence
/// into one outgoing room for the existing declick interval.
#[derive(Default)]
pub(crate) struct LiveRoom {
    active: Option<PreparedIr>,
    leaving: Option<PreparedIr>,
    fade: Ramp,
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
    }

    pub fn active(&self) -> bool {
        self.active.is_some()
    }

    pub fn rings(&self) -> bool {
        self.fade.is_moving() || self.active.as_ref().is_some_and(|ir| ir.room.rings())
    }

    pub fn activate(
        &mut self,
        pool: &mut IrPool,
        send: RoomSend,
        chain: Option<u64>,
        generated: Option<&mut OrbitReverb>,
        slot: usize,
    ) -> bool {
        let destination = chain.map_or(Destination::Orbit(send.orbit), Destination::Chain);
        let key = send
            .identity
            .filter(|&body| body == send.expected)
            .map(|body| IrKey::new(destination, body, send.controls));
        let available = generated.is_some();
        let fallback = if send.controls.ir.is_some() && !available && chain.is_none() {
            let controls = ReverbControls {
                ir: None,
                ..send.controls
            };
            Some(IrKey::new(destination, 0, controls))
        } else {
            None
        };
        let ready = key.filter(|&wanted| self.has(pool, wanted)).or(fallback);
        let staged = self.select(pool, ready, generated, send.rate, send.frame, slot);
        if !staged && !available && chain.is_some() {
            return false;
        }
        if let Some(ir) = send.controls.ir {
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
            pool.report(LiveIrSelection {
                generation: send.generation,
                orbit: send.orbit,
                chain,
                ir,
                result,
                reason,
            });
        }
        staged || available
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
    ) -> bool {
        if self.active.as_ref().map(|ir| ir.key) == key {
            return self.active();
        }
        let next = key.and_then(|key| {
            if self.leaving.as_ref().is_some_and(|ir| ir.key == key) {
                return self.leaving.take();
            }
            let at = pool.idle.iter().position(|ir| ir.key == key)?;
            let mut ir = pool.idle.remove(at);
            ir.room.spread_tail_hops(frame, slot);
            Some(ir)
        });
        if next.is_none() && !self.active() {
            return false;
        }
        if let Some(mut old) = self.leaving.take() {
            old.room.reset();
            pool.idle.push(old);
        } else if self.fade.is_moving()
            && self.active()
            && let Some(room) = generated.as_deref_mut()
        {
            room.reset();
        }
        self.leaving = std::mem::replace(&mut self.active, next);
        self.fade = Ramp::new(0, 0.0);
        if self.leaving.is_some() || generated.is_some_and(|room| room.rings()) {
            self.fade.declick_from(Ramp::new(0, 1.0), rate);
        }
        self.active()
    }

    pub fn process(
        &mut self,
        pool: &mut IrPool,
        mut generated: Option<&mut OrbitReverb>,
        send: &[[f32; REVERB_BLOCK]; 2],
        left: &mut [f32],
        right: &mut [f32],
    ) {
        let frames = left.len();
        let current = self
            .active
            .as_mut()
            .map(|ir| &mut *ir.room)
            .or(generated.as_deref_mut());
        if let Some(room) = current {
            room.process_block(&send[0][..frames], &send[1][..frames], left, right);
        }
        if !self.fade.is_moving() {
            return;
        }
        let old = self.leaving.as_mut().map(|ir| &mut *ir.room).or(generated);
        if let Some(room) = old {
            let silence = &[0.0; REVERB_BLOCK][..frames];
            let mut wet = [[0.0; REVERB_BLOCK]; 2];
            let [l, r] = &mut wet;
            room.process_block(silence, silence, &mut l[..frames], &mut r[..frames]);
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
