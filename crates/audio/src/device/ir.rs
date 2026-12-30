//! Live room preparation. The worker owns its FFT cache for one output
//! rate and dispatch. Only the device producer publishes completed boxes.

use super::inserts::locked;
use super::*;
use crate::assets::SampleChannel;
use crate::live_ir::{Destination, IrKey, PreparedIr, ROOM_LIMIT};
use crate::reverb::{OrbitReverb, ReverbResponse};
use crate::sample::{SAMPLE_BANK_CAPACITY, SampleRef};
use crate::{AudioEvent, DecodedSample, LiveIrSelection, SampleId};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

const ROOM_BYTES: usize = 128 << 20;
const JOBS: usize = 4;

struct Worker {
    jobs: SyncSender<(IrKey, Option<DecodedSample>)>,
    ready: Receiver<PreparedIr>,
}

impl Worker {
    fn start(rate: u32, dispatch: DspDispatch) -> Option<Self> {
        let (jobs, incoming) = sync_channel::<(IrKey, Option<DecodedSample>)>(JOBS + 1);
        let (done, ready) = sync_channel(1);
        std::thread::Builder::new()
            .name("live-ir".into())
            .spawn(move || {
                // A chain and its fallback orbit have separate input histories
                // but share the same spectra.
                let mut last: Option<(u64, ReverbResponse)> = None;
                while let Ok((key, sample)) = incoming.recv() {
                    let room = match &last {
                        Some((body, response))
                            if *body == key.identity && response.params() == key.params =>
                        {
                            response.reverb()
                        }
                        _ => {
                            let room = match sample {
                                Some(sample) => OrbitReverb::generate_custom_with_dispatch(
                                    rate, key.params, &sample, dispatch,
                                ),
                                None => {
                                    OrbitReverb::generate_with_dispatch(rate, key.params, dispatch)
                                }
                            };
                            last = Some((key.identity, room.response()));
                            room
                        }
                    };
                    if done
                        .send(PreparedIr {
                            key,
                            room: Box::new(room),
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self { jobs, ready })
    }
}

#[derive(Default)]
pub(super) struct IrProducer {
    samples: Vec<Option<SampleRef>>,
    worker: Option<Worker>,
    pending: Vec<(IrKey, usize)>,
    shipped: Vec<(IrKey, usize)>,
}

impl IrProducer {
    pub(super) fn remember(&mut self, id: SampleId, sample: Option<SampleRef>) {
        let slot = id.0 as usize;
        if slot < SAMPLE_BANK_CAPACITY {
            if self.samples.len() <= slot {
                self.samples.resize_with(slot + 1, || None);
            }
            self.samples[slot] = sample;
        }
    }

    fn sample(&self, id: SampleId) -> Option<DecodedSample> {
        if let Some(body) = self.samples.get(id.0 as usize).and_then(Option::as_ref) {
            return body.get();
        }
        if id == crate::sample::BUNDLED_BD_SAMPLE_ID {
            return crate::sample::bundled_sample(crate::sample::BundledSample::Bd).ok();
        }
        None
    }

    fn bytes(&self) -> usize {
        self.shipped.iter().map(|(_, bytes)| bytes).sum()
    }

    fn ready(&self, key: IrKey) -> bool {
        self.shipped.iter().any(|(held, _)| *held == key)
    }

    fn publish(&mut self, channel: &SampleChannel, prepared: PreparedIr) {
        let key = prepared.key;
        self.pending.retain(|(held, _)| *held != key);
        if let Some(ir) = key.params.ir
            && self
                .sample(ir.sample)
                .is_none_or(|sample| sample.identity() != key.identity)
        {
            return;
        }
        let bytes = prepared.room.approx_bytes();
        if bytes > ROOM_BYTES {
            return;
        }
        if self.shipped.len() == ROOM_LIMIT || self.bytes() + bytes > ROOM_BYTES {
            channel.ir_pressure.store(true, Ordering::Release);
        } else if channel.ir_installs.push(prepared).is_ok() {
            self.shipped.push((key, bytes));
        }
    }

    fn collect(&mut self, channel: &SampleChannel) {
        for room in channel.ir_returns.drain_available() {
            self.shipped.retain(|(key, _)| *key != room.key);
        }
        while let Some(worker) = &self.worker {
            match worker.ready.try_recv() {
                Ok(room) => self.publish(channel, room),
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.worker = None;
                    self.pending.clear();
                }
            }
        }
    }

    fn request(
        &mut self,
        device: &LiveScalarDevice,
        key: IrKey,
        sample: Option<&DecodedSample>,
    ) -> bool {
        let channel = &device.shared.samples;
        self.collect(channel);
        if self.ready(key) {
            return true;
        }
        if self.shipped.len() == ROOM_LIMIT {
            channel.ir_pressure.store(true, Ordering::Release);
            return false;
        }
        if self.worker.is_none() {
            self.worker = Worker::start(device.sample_rate, device.dispatch());
        }
        let Some(worker) = &self.worker else {
            return false;
        };
        if !self.pending.iter().any(|(held, _)| *held == key) {
            // Reserve a job for a generated fallback during custom IR pressure.
            let limit = JOBS + usize::from(sample.is_none());
            let bytes = sample.map_or(0, |sample| std::mem::size_of_val(sample.pcm()));
            let pending: usize = self.pending.iter().map(|(_, bytes)| bytes).sum();
            if self.pending.len() >= limit
                || bytes > ROOM_BYTES.saturating_sub(pending)
                || worker.jobs.try_send((key, sample.cloned())).is_err()
            {
                return false;
            }
            self.pending.push((key, bytes));
        }
        false
    }

    fn prepare(
        &mut self,
        device: &LiveScalarDevice,
        event: &AudioEvent,
        send: crate::ReverbControls,
    ) -> bool {
        let Some(sample) = send.ir.and_then(|ir| self.sample(ir.sample)) else {
            return false;
        };
        let mut request = |destination| {
            self.request(
                device,
                IrKey::new(destination, sample.identity(), send),
                Some(&sample),
            )
        };
        let orbit = event
            .controls
            .orbit
            .min(crate::scalar::MAX_ORBITS as u8 - 1);
        let mut ready = request(Destination::Orbit(orbit));
        if !event.controls.piano && event.controls.effects.iter().any(Option::is_some) {
            ready &= request(Destination::Chain(event.controls.insert_chain()));
        }
        ready
    }
}

impl LiveScalarDevice {
    pub(super) fn remember_ir_samples(&self, samples: &[(SampleId, DecodedSample)]) {
        let mut producer = locked(&self.ir);
        for (id, sample) in samples {
            producer.remember(*id, Some(SampleRef::new(sample)));
        }
    }

    pub(super) fn clear_ir(&self) {
        let mut producer = locked(&self.ir);
        *producer = IrProducer::default();
        let channel = &self.shared.samples;
        channel.ir_installs.drain_available().for_each(drop);
        channel.ir_returns.drain_available().for_each(drop);
        channel.ir_selections.drain_available().for_each(drop);
        channel.ir_pressure.store(false, Ordering::Release);
    }

    pub(super) fn ir_bytes(&self) -> usize {
        locked(&self.ir).bytes()
    }

    pub(super) fn ir_identity(&self, event: &AudioEvent) -> u64 {
        event
            .controls
            .reverb
            .filter(|room| room.wet > 0.0)
            .and_then(|send| send.ir)
            .and_then(|ir| locked(&self.ir).sample(ir.sample))
            .map_or(0, |sample| sample.identity())
    }

    pub(super) fn collect_ir(&self) {
        locked(&self.ir).collect(&self.shared.samples);
    }

    /// Start preparing the opening orbit without selecting it. Only a
    /// queued build holds the start. Missing samples and full queues do not.
    pub fn warm_orbit_ir(&self, orbit: u8, send: crate::ReverbControls) -> bool {
        let mut producer = locked(&self.ir);
        let Some(sample) = send.ir.and_then(|ir| producer.sample(ir.sample)) else {
            return false;
        };
        let key = IrKey::new(Destination::Orbit(orbit), sample.identity(), send);
        producer.request(self, key, Some(&sample));
        producer.pending.iter().any(|(held, _)| *held == key)
    }

    pub(super) fn observe_ir(&self, event: &AudioEvent, mut send: crate::ReverbControls) {
        let mut producer = locked(&self.ir);
        if !producer.prepare(self, event, send) {
            let orbit = event
                .controls
                .orbit
                .min(crate::scalar::MAX_ORBITS as u8 - 1);
            if locked(&self.reverb_cache)[usize::from(orbit)].is_none() {
                send.ir = None;
                let fallback = IrKey::new(Destination::Orbit(orbit), 0, send);
                producer.request(self, fallback, None);
            }
        }
    }

    /// Drain the bounded prefix of callback selections. A full queue drops
    /// subsequent diagnostics without delaying the render.
    pub fn take_ir_selections(&self) -> Vec<LiveIrSelection> {
        let _producer = locked(&self.ir);
        self.shared
            .samples
            .ir_selections
            .drain_available()
            .collect()
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests {
    use super::*;
    use crate::device::tests::tripwire_assertion_guard;
    use crate::reverb::IrParams;
    use crate::{LiveIrFallback, LiveIrResult, ReverbControls};

    fn impulse(frame: usize) -> DecodedSample {
        let mut pcm = vec![0.0; 2048];
        pcm[frame] = 1.0;
        DecodedSample::from_parts(48_000, 1, pcm).expect("mono impulse")
    }

    fn hit(id: u32, frame: u64) -> AudioEvent {
        AudioEvent {
            onset_id: frame + 1,
            generation: 1,
            ui_visuals: 0,
            target_frame: frame,
            onset_lead: 0.0,
            freq_hz: 440.0,
            gain: 0.5,
            duration_secs: 0.003,
            controls: crate::OscillatorControls {
                reverb: Some(ReverbControls {
                    wet: 1.0,
                    size_secs: 0.05,
                    fade_secs: 0.01,
                    lp_start_hz: 15_000.0,
                    lp_end_hz: 1_000.0,
                    ir: Some(IrParams {
                        sample: SampleId(id),
                        speed: 1.0,
                        begin: 0.0,
                    }),
                }),
                dry: Some(0.0),
                ..Default::default()
            },
            sample: None,
            synth: None,
            wavetable: None,
            cut: None,
        }
    }

    fn warm(device: &LiveScalarDevice, event: &AudioEvent) {
        let until = Instant::now() + Duration::from_secs(5);
        let send = event.controls.reverb.expect("test hit has a room send");
        while !locked(&device.ir).prepare(device, event, send) {
            assert!(Instant::now() < until, "room did not arrive");
            std::thread::yield_now();
        }
    }

    fn transform(event: &mut AudioEvent) -> &mut IrParams {
        event
            .controls
            .reverb
            .as_mut()
            .and_then(|send| send.ir.as_mut())
            .expect("test hit has a custom impulse")
    }

    fn first_wet(stereo: &[f32]) -> usize {
        stereo
            .as_chunks::<2>()
            .0
            .iter()
            .position(|pair| pair[0].abs() > 0.00001)
            .expect("audible room")
    }

    #[test]
    fn lookahead_selects_each_ir_at_its_hit_without_callback_allocation() {
        let _guard = tripwire_assertion_guard();
        let samples = [(SampleId(1), impulse(256)), (SampleId(2), impulse(1280))];
        let mut out = ManualLiveOutput::new_with_samples(48_000, 1, &samples).unwrap();
        let mut batch = LiveReverbBatch::default();
        for (n, id) in [1, 2, 1, 2, 2].into_iter().enumerate() {
            let mut event = hit(id, n as u64 * 8192);
            if n == 3 {
                transform(&mut event).speed = 2.0;
            } else if n == 4 {
                transform(&mut event).begin = 0.25;
            }
            warm(out.device(), &event);
            batch.observe_prepared(out.device(), &event);
            assert!(out.device().push(event));
        }
        batch.flush(out.device());
        assert!(out.device().take_ir_selections().is_empty());
        let mut block = vec![0.0; 8192 * 2];
        for (id, delay) in [(1, 256), (2, 1280), (1, 256), (2, 640), (2, 768)] {
            let before = tripwire::Violations::capture();
            out.render(&mut block);
            assert!(tripwire::Violations::capture().since(before).clean());
            let at = first_wet(&block);
            assert!(
                (delay..delay + 64).contains(&at),
                "expected {delay}, heard {at}"
            );
            let results = out.device().take_ir_selections();
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].ir.sample, SampleId(id));
            assert_eq!(results[0].result, LiveIrResult::Custom);
        }
    }

    #[test]
    fn a_sample_and_its_room_keep_independent_identities() {
        use crate::confirmation::WindowOutcome::{Confirmed, MissingSample};
        use crate::device::tests::{confirmation_event, confirmation_offer};

        let samples = [(SampleId(1), impulse(32)), (SampleId(2), impulse(256))];
        let mut out = ManualLiveOutput::new_with_samples(48_000, 1, &samples).unwrap();
        let channel = out.device().confirmations();
        warm(out.device(), &hit(2, 0));

        let source = samples[0].1.identity();
        let room = samples[1].1.identity();
        let mut block = vec![0.0; 4096 * 2];
        for (token, expected, outcome) in [
            (1, Some(source), Confirmed),
            (2, None, MissingSample),
            (3, Some(0), MissingSample),
            (4, Some(room), MissingSample),
            (5, Some(source), Confirmed),
        ] {
            let frame = out.device().clock_frames();
            let offer = confirmation_offer(&channel, token, 1, frame, frame + 4096, 1);
            let mut queued = confirmation_event(offer, 0, frame);
            queued.event = hit(2, frame);
            queued.event.sample = Some(crate::SampleControls {
                sample: SampleId(1),
                playback_rate: 1.0,
                begin: 0.0,
                end: 1.0,
                hold: crate::SampleHold::Hap,
                muted: false,
                loop_secs: None,
                envelope_peak: 1.0,
                reversed: false,
                nudge_secs: 0.0,
                cut: None,
                stack_cut: None,
            });
            queued.expected_sample_identity = expected;
            assert!(channel.publish(offer));
            assert!(out.device().push(queued));
            out.render(&mut block);

            let receipt = channel.pop_terminal().expect("source confirmation");
            assert_eq!(receipt.key, offer.key);
            assert_eq!(receipt.outcome, outcome);
            let selections = out.device().take_ir_selections();
            assert_eq!(selections.len(), 1);
            assert_eq!(selections[0].result, LiveIrResult::Custom);
            assert!((288..352).contains(&first_wet(&block)));
        }
    }

    #[test]
    fn a_replaced_body_and_a_superseded_hit_cannot_select_a_warm_room() {
        let mut out = ManualLiveOutput::new(48_000, 1).unwrap();
        let original = impulse(1280);
        let device = out.device();
        device
            .install_sample(SampleId(1), original.clone())
            .unwrap();
        warm(device, &hit(1, 0));
        assert!(device.push(hit(1, 0)));
        assert!(device.push(hit(1, 4096)));
        let replaced = impulse(256);
        device
            .install_sample(SampleId(1), replaced.clone())
            .unwrap();
        warm(device, &hit(1, 0));
        device.set_generation(2, 4096, TakeoverCut::None);
        let mut next = hit(1, 4096);
        next.generation = 2;
        assert!(device.push(next));
        let mut block = vec![0.0; 4096 * 2];
        out.render(&mut block);
        let results = out.device().take_ir_selections();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].reason, Some(LiveIrFallback::ReplacedSample));
        assert_eq!(results[0].result, LiveIrResult::Dry);
        assert!(block.iter().all(|s| *s == 0.0));
        out.render(&mut block);
        let results = out.device().take_ir_selections();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].generation, 2);
        assert_eq!(results[0].result, LiveIrResult::Custom);
        assert!((256..320).contains(&first_wet(&block)));
    }

    #[test]
    fn a_chain_processes_its_own_wet_return_before_the_orbit() {
        struct Swap(crate::InsertKey);
        impl crate::OrbitInsert for Swap {
            fn key(&self) -> crate::InsertKey {
                self.0
            }
            fn set_param(&mut self, _: crate::InsertParam, _: u32) {}
            fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
                left.swap_with_slice(right);
            }
        }
        let mut pcm = vec![0.0; 4096];
        pcm[512] = 1.0;
        let ir = DecodedSample::from_parts(48_000, 2, pcm).unwrap();
        let mut out =
            ManualLiveOutput::new_with_samples(48_000, 1, &[(SampleId(1), ir.clone())]).unwrap();
        let device = out.device();
        device.set_insert_provider(Arc::new(|key, _, _| Some(Box::new(Swap(key)))));
        let mut event = hit(1, 0);
        event.controls.effects[0] = Some(crate::InsertControls::new(crate::InsertKey {
            plugin: 1,
            preset: 0,
        }));
        event.controls.insert_chain = Some(42);
        warm(device, &event);
        let mut batch = LiveReverbBatch::default();
        batch.observe_prepared(device, &event);
        assert!(device.push(event));
        batch.flush(device);
        let mut block = vec![0.0; 4096 * 2];
        out.render(&mut block);
        let selections = out.device().take_ir_selections();
        assert_eq!(selections[0].chain, Some(42));
        assert_eq!(selections[0].result, LiveIrResult::Custom);
        assert!(
            block
                .as_chunks::<2>()
                .0
                .iter()
                .all(|p| p[0].abs() < 0.00001)
        );
        assert!(
            block
                .as_chunks::<2>()
                .0
                .iter()
                .any(|p| p[1].abs() > 0.00001)
        );
    }

    #[test]
    fn pressure_returns_an_idle_room_and_keeps_the_active_tail() {
        let _guard = tripwire_assertion_guard();
        let sample = impulse(1280);
        let mut out =
            ManualLiveOutput::new_with_samples(48_000, 1, &[(SampleId(1), sample.clone())])
                .unwrap();
        let changed = |index: usize| {
            let mut event = hit(1, 0);
            transform(&mut event).begin = index as f32 / 128.0;
            event
        };
        for i in 0..ROOM_LIMIT {
            warm(out.device(), &changed(i));
        }
        assert!(out.device().push(changed(0)));
        let mut refused = changed(ROOM_LIMIT);
        refused.target_frame = 4096;
        let orbit = refused.controls.orbit;
        let mut generated = refused.controls.reverb.unwrap();
        generated.ir = None;
        out.device().ensure_reverb(
            usize::from(orbit),
            IrKey::new(Destination::Orbit(orbit), 0, generated).params,
        );
        let mut batch = LiveReverbBatch::default();
        batch.observe_prepared(out.device(), &refused);
        assert!(out.device().push(refused.clone()));
        let before = tripwire::Violations::capture();
        out.render(&mut [0.0; 254]);

        let mut block = [0.0; 4096];
        for chunk in block.chunks_mut(190) {
            out.render(chunk);
        }
        assert!(tripwire::Violations::capture().since(before).clean());
        assert!(block.iter().any(|s| s.abs() > 0.00001));
        out.render(&mut [0.0; 4096]);
        let selections = out.device().take_ir_selections();
        assert_eq!(selections[0].result, LiveIrResult::Custom);
        assert_eq!(selections[1].result, LiveIrResult::Generated);
        assert_eq!(selections[1].reason, Some(LiveIrFallback::NotReady));
        warm(out.device(), &refused);
        refused.target_frame = 4608;
        assert!(out.device().push(refused));
        out.render(&mut block);
        let recovered = out.device().take_ir_selections();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].result, LiveIrResult::Custom);
        assert_eq!(out.device().report().asset_queues.leaked, 0);
    }

    #[test]
    fn same_rate_recycle_discards_the_previous_bank_and_pending_rooms() {
        let mut device = LiveScalarDevice::start_silent(48_000, 1).unwrap();
        let old = impulse(256);
        device.install_sample(SampleId(1), old).unwrap();
        warm(&device, &hit(1, 0));
        let replacement = [(SampleId(1), impulse(1280))];
        device
            .recycle_output_to_with_samples(Some(SILENT_OUTPUT_NAME), &replacement, || false)
            .unwrap();
        assert_eq!(device.memory().reverbs, 0);
        assert_eq!(device.ir_identity(&hit(1, 0)), replacement[0].1.identity());
        warm(&device, &hit(1, 0));
    }

    #[test]
    fn missing_ir_uses_a_generated_room_and_zero_send_selects_nothing() {
        let mut out = ManualLiveOutput::new(48_000, 1).unwrap();
        let mut batch = LiveReverbBatch::default();
        let device = out.device();
        let mut zero = hit(1, 128);
        zero.controls.reverb.as_mut().unwrap().wet = 0.0;
        for event in [hit(1, 0), zero] {
            batch.observe_prepared(device, &event);
            assert!(device.push(event));
        }
        let until = Instant::now() + Duration::from_secs(5);
        while device.memory().reverbs == 0 {
            assert!(Instant::now() < until);
            batch.flush(device);
            std::thread::yield_now();
        }
        let mut block = vec![0.0; 4096];
        out.render(&mut block);
        let selections = out.device().take_ir_selections();
        assert_eq!(selections.len(), 1);
        assert_eq!(selections[0].reason, Some(LiveIrFallback::MissingSample));
        assert_eq!(selections[0].result, LiveIrResult::Generated);
        assert!(block.iter().any(|s| s.abs() > 0.00001));
    }
}
