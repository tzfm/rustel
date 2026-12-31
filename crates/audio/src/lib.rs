//! Rust-owned audio backend facade for the headless rustel runtime.

#![forbid(unsafe_op_in_unsafe_fn)]

/// Fixed post-mix history retained when live visual analysis is enabled.
pub const LIVE_ANALYSIS_WINDOW_SAMPLES: usize = 4096;
/// Frames of left and right the master tap keeps for a stereo picture:
/// about 21 ms at 48 kHz, a vectorscope's worth.
pub const LIVE_ANALYSIS_SIDES_SAMPLES: usize = 1024;

// Constructed only by the device layer; the types stay compiled (and
// warning-free) so feature-less builds keep type-checking the live consumer.
pub use live::TakeoverCut;
pub mod assets;
pub mod backend;
mod biquad;
mod biquad_kernel;
mod buffer;
pub mod bytebeat;
pub mod confirmation;
mod convolution_kernel;
#[cfg(feature = "device-audio")]
pub mod device;
mod device_facts;
mod dispatch;
pub mod distortion;
mod fft;
pub mod input;
pub mod insert;
pub mod limiter;
pub mod live;
pub mod live_control;
mod live_ir;
pub use live_ir::{LiveIrFallback, LiveIrResult, LiveIrSelection};
pub mod meter;
#[cfg(windows)]
pub mod mmcss;
mod oscillator_kernel;
mod output_options;
mod partials;
mod periodic_wave;
// Only a device output starts plugin workers.
#[cfg_attr(not(feature = "device-audio"), allow(dead_code))]
mod pool;
pub mod power_mode;
pub mod pressure;
#[cfg(feature = "device-audio")]
mod realtime;
pub mod render;
pub mod resample;
pub mod reverb;
pub mod ring;
mod sample;
pub mod scalar;
#[cfg_attr(not(feature = "device-audio"), allow(dead_code))]
pub mod stretch;
mod supersaw_kernel;
pub mod time_stretch;
pub mod tripwire;
pub mod warp;
mod wavetable_kernel;
pub mod zzfx;

pub use assets::KabelPublication;
pub use rustel_kabel;

pub use backend::{
    AudioBackend, BYTEBEAT_EXPRESSIONS, BusMod, CompactKabelControls, CompressorControls,
    DelayControls, DuckControls, DuckTarget, EnvMod, Envelope, EnvelopeParam, FilterControls,
    FilterEnvelope, FilterLfoKind, FilterStages, FmControls, FmOperator, FmRoute, FmWave, FxStage,
    GoaBd, GroupUpdate, KabelControls, LfoMod, MAX_BUSES, MAX_DUCK_TARGETS, MAX_FM_OPERATORS,
    MAX_FM_ROUTES, MAX_FX_STAGES, MAX_VOICE_MODS, ModTarget, ModulatorParam, OnsetEvent,
    OscillatorControls, PartialsControls, PhaserControls, PitchEnvControls, PulseWidthLfoControls,
    ReverbControls, ShapeControls, StaticBiquad, SynthSource, TransientControls, TremoloControls,
    VibratoControls, VowelControls, Waveform, WavetableControls, fm_operator_slot,
};
pub use buffer::{AudioBufferError, AudioBufferPreference, AudioBufferRange};
pub use convolution_kernel::{ConvolutionKernelKind, selected_convolution_kernel_kind};
#[cfg(feature = "device-audio")]
pub use device::{
    AssetQueuePressureSnapshot, AudioDeviceInfo, AudioInput, CallbackTripwireArmError,
    DevicePlaybackError, KabelInputProvider, LiveAnalysisSnapshot, LiveDeviceMemory,
    LiveDeviceReport, LiveReverbBatch, LiveScalarDevice, RecordCapture, RecordCaptureError,
    SILENT_OUTPUT_NAME, ScalarDevice, audio_device_inventory, audio_devices, input_retry_delay,
    prime_playback_host,
};
pub use device_facts::{
    AudioHost, AudioInputFacts, AudioOutputFacts, AudioSampleFormat, AudioStreamFacts,
};
pub use dispatch::DspDispatch;
pub use distortion::{DISTORTION_ALGORITHMS, DistortControls};
pub use insert::{
    EFFECT_CHAIN, INSERT_DRAIN_QUIET_SECONDS, INSERT_SLOTS, InsertChains, InsertControls,
    InsertKey, InsertNames, InsertNote, InsertParam, InsertProvider, InsertSlot, InsertTurn,
    InsertValue, InsertValues, MAX_INSERT_BUSES, MAX_INSERT_PARAMS, NO_STAGE, OrbitInsert,
    effect_slot, instrument_slot,
};
pub use limiter::{Character as LimiterCharacter, DEFAULT_THRESHOLD_DB, Limiter};
pub use live::{
    LINE_ARM_WITHDRAWN, LiveBlockReport, LiveFlipAtomics, LiveScalarBackend, MAX_LIVE_VOICES,
};
pub use meter::{
    LimiterSettings, MasterLevels, MasterMeter, MasterMeterShared, SILENCE_LUFS, db_to_linear,
    linear_to_db,
};
pub use output_options::LiveOutputOptions;
pub use partials::{partials_list, played_partials, register_partials};
#[cfg(any(test, feature = "test-support"))]
pub use pool::set_plugin_pool_for_test;
pub use pressure::{RealtimePool, RealtimePressureSnapshot};
#[cfg(feature = "device-audio")]
pub use realtime::RealtimeLoadSnapshot;
pub use render::{
    RENDER_CANCELLED, RENDER_ENDED_BEFORE_AUDIO, RenderControl, RenderLimiter, RenderTick,
    SilenceStop, WavSampleFormat, check_stems_folder, render_pcm, render_pcm_events,
    render_pcm_events_until, stems_folder, write_pcm16_wav, write_pcm16_wav_controlled,
    write_pcm16_wav_reporting, write_stems_wav_events_controlled, write_wav_controlled,
    write_wav_events_controlled, write_wav_reporting,
};
pub use ring::{AudioEvent, QueuedAudioEvent, Ring};
pub use sample::{
    BUNDLED_BD_SAMPLE_ID, BUNDLED_BD_SAMPLE_IDENTITY, BundledSample, DEFAULT_SAMPLE_PCM_BYTES,
    DecodedSample, MAX_SAMPLE_PCM_BYTES, MIN_SAMPLE_PCM_BYTES, SAMPLE_BANK_CAPACITY, SampleBank,
    SampleControls, SampleHold, SampleId, SampleResamplingMode, decode_pcm16_mono_wav, decode_wav,
    format_sample_bytes, sample_pcm_ceiling, set_sample_pcm_ceiling,
};
pub use scalar::{
    MAX_ACTIVE_VOICES, MAX_CONFIGURABLE_POLYPHONY, MAX_KABEL_BYTES, MAX_KABEL_GRAPHS, MAX_ORBITS,
    MAX_PENDING_EVENTS, MAX_POLYPHONY, ScalarBackend,
};
pub use supersaw_kernel::{SupersawKernelKind, selected_supersaw_kernel_kind};
pub use warp::{WarpMode, warp_phase};
pub use wavetable_kernel::{WavetableKernelKind, selected_wavetable_kernel_kind};
