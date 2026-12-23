//! Two small VST3 plugins in one bundle, for the plugin host tests.
//!
//! The first is an effect: a gain with a beat gate, a delay and a fault.
//! The effect has a processor class and a controller class, as most plugins
//! do. The state is 24 bytes: the gain, the gate and the delay as three
//! little-endian `f64` values. A state of 16 bytes has the gain and the
//! gate, and loads with a delay of 0.
//!
//! The second is an instrument: one sine for each note, with no input and
//! no parameters.

// The numbers of a VST3 enum are `u32` on Unix and `i32` on Windows, so a
// cast that does nothing on one system is necessary on the other.
#![allow(clippy::unnecessary_cast)]

use std::cell::{Cell, RefCell};
use std::ffi::{CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use std::{ptr, slice};

use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{Class, ComPtr, ComRef, ComWrapper, Interface, uid};

/// The name of the effect, and the name of the bundle.
pub const NAME: &str = "Rustel Fixture";
/// The name of the instrument. A note gives a sine at the pitch of the
/// note, with a peak of [`TONE_LEVEL`] at velocity 1, for the length of the
/// note.
pub const TONE_NAME: &str = "Rustel Fixture Tone";
pub const TONE_LEVEL: f32 = 0.25;
/// Parameter "Gain": the output level, 1 at the start.
pub const PARAM_GAIN: u32 = 100;
/// Parameter "Beat Gate": at 0.5 and above, the second half of each beat
/// is silent.
pub const PARAM_GATE: u32 = 101;
/// Parameter "Bypass": at 0.5 and above, the plugin writes no output, as a
/// plugin that counts on one block for input and output.
pub const PARAM_BYPASS: u32 = 102;
/// Parameter "Delay": the effect delays its output by the value times 4096
/// frames, to the nearest frame, and gives that delay as its latency. The
/// delay takes the value the parameter has when the plugin turns on. A
/// block whose last Delay value differs from the delay in use asks the host
/// for a restart, through a message to the controller, as a plugin with a
/// latency from a value does. See also [`LATE_LATENCY_ENV`].
pub const PARAM_DELAY: u32 = 103;
/// The longest delay of the effect in frames: see [`PARAM_DELAY`].
const MAX_DELAY: usize = 4096;
/// Parameter "Fault": at 0.5 and above, each sample of the output is no
/// number and the block is refused, as a plugin that breaks. From 0.25 to
/// 0.5, the effect plays as before and refuses the block. A state carries
/// no fault, so a preset never breaks the plugin.
pub const PARAM_FAULT: u32 = 104;
/// Instrument parameter "Gain": scales the output level, 1 at the start.
pub const TONE_PARAM_GAIN: u32 = 200;
/// Hidden instrument parameter mapped to MIDI CC 1 (mod wheel), 0 at the start.
/// Scales output level by `1 + modwheel`.
pub const TONE_PARAM_MODWHEEL: u32 = 201;
/// Hidden instrument parameter mapped to MIDI channel aftertouch, 0 at the
/// start. Scales output level by `1 + 0.5 * aftertouch`.
pub const TONE_PARAM_AFTERTOUCH: u32 = 202;
/// Hidden instrument parameter mapped to MIDI pitch bend, 0.5 at the start.
/// Bends pitch by `(pitchbend - 0.5) * 4` semitones.
pub const TONE_PARAM_PITCHBEND: u32 = 203;
/// Visible instrument parameter "Brightness" mapped to MIDI CC 74, 0 at the
/// start. Adds a second harmonic scaled by `0.5 * brightness`.
pub const TONE_PARAM_BRIGHTNESS: u32 = 204;

const PROCESSOR: TUID = uid(0x52757374, 0x656C4669, 0x78747572, 0x65507263);
const CONTROLLER: TUID = uid(0x52757374, 0x656C4669, 0x78747572, 0x6543746C);
const TONE: TUID = uid(0x52757374, 0x656C4669, 0x78747572, 0x65546F6E);
/// The processor class id as a `.vstpreset` file writes it.
const PROCESSOR_TEXT: &str = "52757374656C46697874757265507263";

/// This crate's folder in the Cargo 1.100 build layout:
/// `build/<package>/<hash>/out/`.
const BUILD_PACKAGE: &str = "rustel-vst3-fixture";

/// The compiled plugin library of this crate. Cargo before 1.100 placed it
/// next to the test program in `deps/`. Cargo 1.100 gives every build unit
/// its own `build/<package>/<hash>/out/` folder, so the library then sits
/// with this crate's unit, away from the test program.
fn library() -> PathBuf {
    let name = format!(
        "{}rustel_vst3_fixture{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    );
    let program = std::env::current_exe().expect("test program path");
    let beside = program.parent().expect("test program folder").join(&name);
    if beside.is_file() {
        return beside;
    }
    newest_unit_copy(&program, &name).unwrap_or(beside)
}

/// The newest copy of `name` under this crate's unit folders of the profile
/// the test program runs from. A changed build makes a new hash folder and
/// keeps the old copy until Cargo collects it, so the newest is the live one.
fn newest_unit_copy(program: &Path, name: &str) -> Option<PathBuf> {
    let units = program
        .ancestors()
        .skip(1)
        .find(|folder| folder.join("build").join(BUILD_PACKAGE).is_dir())?
        .join("build")
        .join(BUILD_PACKAGE);
    std::fs::read_dir(units)
        .expect("read the fixture unit folders")
        .flatten()
        .filter_map(|entry| {
            let path = entry.path().join("out").join(name);
            let modified = std::fs::metadata(&path).ok()?.modified().ok()?;
            Some((modified, path))
        })
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, path)| path)
}

/// Puts the plugin in a VST3 bundle under `folder` and returns the bundle
/// path.
pub fn install(folder: &Path) -> PathBuf {
    let library = library();
    let bundle = folder.join(format!("{NAME}.vst3"));
    let contents = bundle.join("Contents");
    let binary = if cfg!(target_os = "macos") {
        std::fs::create_dir_all(contents.join("MacOS")).expect("bundle folder");
        std::fs::write(
            contents.join("Info.plist"),
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
                 <key>CFBundleExecutable</key><string>{NAME}</string>\
                 <key>CFBundleIdentifier</key><string>rustel.fixture</string>\
                 <key>CFBundlePackageType</key><string>BNDL</string></dict></plist>\n"
            ),
        )
        .expect("bundle property list");
        contents.join("MacOS").join(NAME)
    } else if cfg!(windows) {
        // The VST3 name for 64-bit ARM on Windows is `arm64`.
        let arch = match std::env::consts::ARCH {
            "aarch64" => "arm64",
            arch => arch,
        };
        let arch = contents.join(format!("{arch}-win"));
        std::fs::create_dir_all(&arch).expect("bundle folder");
        arch.join(format!("{NAME}.vst3"))
    } else {
        let arch = contents.join(format!("{}-linux", std::env::consts::ARCH));
        std::fs::create_dir_all(&arch).expect("bundle folder");
        arch.join(format!("{NAME}.so"))
    };
    std::fs::copy(&library, &binary)
        .unwrap_or_else(|error| panic!("copy {}: {error}", library.display()));
    bundle
}

/// The bytes of a `.vstpreset` file that sets the gain and the gate. The
/// state is 16 bytes, so the delay loads as 0.
pub fn preset(gain: f64, gate: f64) -> Vec<u8> {
    preset_file(&[gain, gate])
}

/// The bytes of a `.vstpreset` file that sets the gain, the gate and the
/// delay.
pub fn preset_with_delay(gain: f64, gate: f64, delay: f64) -> Vec<u8> {
    preset_file(&[gain, gate, delay])
}

/// The bytes of a `.vstpreset` file with `values` as the state, each one a
/// little-endian `f64`. A state of 16 or 24 bytes loads, and the effect
/// refuses each other state.
pub fn preset_file(values: &[f64]) -> Vec<u8> {
    let state: Vec<u8> = values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    let mut file = b"VST3".to_vec();
    file.extend(1i32.to_le_bytes());
    file.extend(PROCESSOR_TEXT.as_bytes());
    let data_offset = file.len() as i64 + 8;
    file.extend((data_offset + state.len() as i64).to_le_bytes());
    file.extend(&state);
    file.extend(b"List");
    file.extend(1i32.to_le_bytes());
    file.extend(b"Comp");
    file.extend(data_offset.to_le_bytes());
    file.extend((state.len() as i64).to_le_bytes());
    file
}

fn copy_cstring(src: &str, dst: &mut [c_char]) {
    let text = CString::new(src).unwrap_or_default();
    for (src, dst) in text.as_bytes_with_nul().iter().zip(dst.iter_mut()) {
        *dst = *src as c_char;
    }
    if let Some(last) = dst.last_mut() {
        *last = 0;
    }
}

fn copy_wstring(src: &str, dst: &mut [TChar]) {
    let mut len = 0;
    for (src, dst) in src.encode_utf16().zip(dst.iter_mut()) {
        *dst = src as TChar;
        len += 1;
    }
    let end = len.min(dst.len() - 1);
    dst[end] = 0;
}

/// The parameter values, shared by the two classes' own copies.
struct Values {
    gain: AtomicU64,
    gate: AtomicU64,
    bypass: AtomicU64,
    delay: AtomicU64,
    fault: AtomicU64,
}

impl Values {
    fn new() -> Self {
        Self {
            gain: AtomicU64::new(1.0f64.to_bits()),
            gate: AtomicU64::new(0.0f64.to_bits()),
            bypass: AtomicU64::new(0.0f64.to_bits()),
            delay: AtomicU64::new(0.0f64.to_bits()),
            fault: AtomicU64::new(0.0f64.to_bits()),
        }
    }

    fn slot(&self, id: u32) -> Option<&AtomicU64> {
        match id {
            PARAM_GAIN => Some(&self.gain),
            PARAM_GATE => Some(&self.gate),
            PARAM_BYPASS => Some(&self.bypass),
            PARAM_DELAY => Some(&self.delay),
            PARAM_FAULT => Some(&self.fault),
            _ => None,
        }
    }

    fn get(&self, id: u32) -> f64 {
        self.slot(id)
            .map_or(0.0, |slot| f64::from_bits(slot.load(Ordering::Relaxed)))
    }

    fn set(&self, id: u32, value: f64) -> bool {
        match self.slot(id) {
            Some(slot) => {
                slot.store(value.to_bits(), Ordering::Relaxed);
                true
            }
            None => false,
        }
    }

    /// Reads the three values from a state stream. A state of 16 bytes
    /// loads with a delay of 0.
    unsafe fn read(&self, stream: *mut IBStream) -> tresult {
        let Some(stream) = (unsafe { ComRef::from_raw(stream) }) else {
            return kInvalidArgument;
        };
        // The bytes a state of 16 bytes does not fill stay 0.
        let mut bytes = [0u8; 24];
        let mut count = 0;
        // SAFETY: `bytes` holds the 24 bytes the call writes at most, and
        // `count` is a valid out-pointer.
        let result = unsafe { stream.read(bytes.as_mut_ptr().cast(), 24, &mut count) };
        if result != kResultOk || !matches!(count, 16 | 24) {
            return kResultFalse;
        }
        let value = |at: usize| {
            f64::from_le_bytes(
                bytes[at..at + 8]
                    .try_into()
                    .expect("the slice has the right length"),
            )
        };
        self.set(PARAM_GAIN, value(0));
        self.set(PARAM_GATE, value(8));
        self.set(PARAM_DELAY, value(16));
        kResultOk
    }

    unsafe fn write(&self, stream: *mut IBStream) -> tresult {
        let Some(stream) = (unsafe { ComRef::from_raw(stream) }) else {
            return kInvalidArgument;
        };
        let mut bytes = self.get(PARAM_GAIN).to_le_bytes().to_vec();
        bytes.extend(self.get(PARAM_GATE).to_le_bytes());
        bytes.extend(self.get(PARAM_DELAY).to_le_bytes());
        let mut count = 0;
        // SAFETY: `bytes` holds the 24 bytes the call reads, and `count` is a
        // valid out-pointer.
        unsafe { stream.write(bytes.as_mut_ptr().cast(), 24, &mut count) }
    }
}

/// The delay of the effect: see [`PARAM_DELAY`].
struct Delay {
    /// The frames of the delay, taken when the plugin turns on.
    frames: usize,
    /// The place in the ring of the next frame.
    at: usize,
    /// The last frames of the two channels. The ring has room for the
    /// longest delay from the start, so the audio call allocates nothing.
    ring: Vec<[f32; 2]>,
}

impl Delay {
    fn new() -> Self {
        Self {
            frames: 0,
            at: 0,
            ring: vec![[0.0; 2]; MAX_DELAY],
        }
    }

    /// Starts a delay of `frames`, the longest delay at most, with silence
    /// in the ring.
    fn start(&mut self, frames: usize) {
        self.frames = frames.min(MAX_DELAY);
        self.at = 0;
        self.ring.fill([0.0; 2]);
    }

    /// Takes one frame in, and gives the frame that came in `frames`
    /// frames before it.
    fn pass(&mut self, frame: [f32; 2]) -> [f32; 2] {
        if self.frames == 0 {
            return frame;
        }
        let out = std::mem::replace(&mut self.ring[self.at], frame);
        self.at = (self.at + 1) % self.frames;
        out
    }
}

/// The echo of the effect: see [`ECHO_ENV`].
struct Echo {
    /// The time of the echo in milliseconds, read one time, with the
    /// plugin.
    millis: u32,
    /// The place in the ring of the next frame.
    at: usize,
    /// The frames of the time of the echo. The ring takes its size at
    /// `setupProcessing`, so the audio call allocates nothing.
    ring: Vec<[f32; 2]>,
}

impl Echo {
    fn new() -> Self {
        let millis = std::env::var(ECHO_ENV)
            .ok()
            .and_then(|text| text.parse().ok());
        Self {
            millis: millis.unwrap_or(0),
            at: 0,
            ring: Vec::new(),
        }
    }

    /// Gives the ring the frames of the echo at `sample_rate`.
    fn setup(&mut self, sample_rate: f64) {
        let frames = f64::from(self.millis) * sample_rate / 1000.0;
        self.ring = vec![[0.0; 2]; frames.round() as usize];
        self.at = 0;
    }

    /// Starts the echo with silence in the ring.
    fn start(&mut self) {
        self.ring.fill([0.0; 2]);
        self.at = 0;
    }

    /// Takes one frame in, and gives the frame that came in the time of the
    /// echo before it, or silence with no echo.
    fn pass(&mut self, frame: [f32; 2]) -> [f32; 2] {
        let Some(place) = self.ring.get_mut(self.at) else {
            return [0.0; 2];
        };
        let out = std::mem::replace(place, frame);
        self.at = (self.at + 1) % self.ring.len();
        out
    }
}

struct Processor {
    values: Values,
    delay: RefCell<Delay>,
    /// See [`ECHO_ENV`].
    echo: RefCell<Echo>,
    /// Read one time, with the plugin: the audio call reads no variable.
    prints: bool,
    /// The spin of each process call: see [`COST_ENV`].
    cost: Duration,
    /// The sleep of each setActive call: see [`SLOW_ACTIVATE_ENV`].
    activate: Duration,
    /// See [`PROCESS_MARK_ENV`].
    mark: Option<ProcessMark>,
    /// See [`MODE_MARK_ENV`] and [`REALTIME_ONLY_ENV`].
    modes: Modes,
    /// The host context of `initialize`: it makes the message of `connect`.
    host: RefCell<Option<ComPtr<IHostApplication>>>,
    /// The controller and the message that asks it for a restart, from
    /// `connect` to `disconnect`: see [`PARAM_DELAY`].
    peer: RefCell<Option<(ComPtr<IConnectionPoint>, ComPtr<IMessage>)>>,
    /// The Delay value of the last setActive(1): the delay in use.
    in_use: Cell<f64>,
    /// See [`LATE_LATENCY_ENV`]. Read one time, with the plugin.
    late: bool,
    /// True from a setActive(1) to the end of the first block after it.
    first: Cell<bool>,
    /// The Delay value the first block after the last setActive(1) found.
    found: Cell<Option<f64>>,
    /// See [`RATE_LATENCY_ENV`]. Read one time, with the plugin.
    timed: bool,
    /// The rate of the last setupProcessing.
    rate: Cell<f64>,
    /// The rate the first block after the last setActive(1) found, or the
    /// rate of the first setupProcessing: see [`RATE_LATENCY_ENV`].
    rate_found: Cell<f64>,
    /// The rate of the delay in use: see [`RATE_LATENCY_ENV`].
    delay_rate: Cell<f64>,
    /// The first blocks that still break: see [`EARLY_FAULT_ENV`].
    early: Cell<u32>,
}

impl Processor {
    /// A new copy. The copy reads each variable here, so a block reads
    /// none.
    fn new() -> Self {
        Self {
            values: Values::new(),
            delay: RefCell::new(Delay::new()),
            echo: RefCell::new(Echo::new()),
            prints: std::env::var_os(PRINT_ENV).is_some(),
            cost: process_cost(),
            activate: activate_time(),
            mark: ProcessMark::new(),
            modes: Modes::new(),
            host: RefCell::new(None),
            peer: RefCell::new(None),
            in_use: Cell::new(0.0),
            late: std::env::var_os(LATE_LATENCY_ENV).is_some(),
            first: Cell::new(false),
            found: Cell::new(None),
            timed: std::env::var_os(RATE_LATENCY_ENV).is_some(),
            rate: Cell::new(0.0),
            rate_found: Cell::new(0.0),
            delay_rate: Cell::new(0.0),
            early: Cell::new(if std::env::var_os(EARLY_FAULT_ENV).is_some() {
                EARLY_FAULT_BLOCKS
            } else {
                0
            }),
        }
    }

    /// Asks the controller for a restart when `value` differs from the
    /// delay in use. Makes no allocation and takes no lock.
    fn check_delay(&self, value: f64) {
        if value != self.in_use.get() {
            self.ask_restart();
        }
    }

    /// Asks the controller for a restart. Makes no allocation and takes no
    /// lock.
    fn ask_restart(&self) {
        if let Some((peer, message)) = &*self.peer.borrow() {
            // SAFETY: the message lives while the processor holds it.
            unsafe { peer.notify(message.as_ptr()) };
        }
    }
}

/// The final release of the object, wherever it runs: a host that ends the
/// plugin on the main thread destroys it there.
impl Drop for Processor {
    fn drop(&mut self) {
        thread_mark("destroy");
    }
}

impl Class for Processor {
    type Interfaces = (IComponent, IAudioProcessor, IConnectionPoint);
}

impl IPluginBaseTrait for Processor {
    unsafe fn initialize(&self, context: *mut FUnknown) -> tresult {
        slow_load(SLOW_CLASS_ENV);
        // SAFETY: the host gives a context that lives for the call.
        let host = unsafe { ComRef::from_raw(context) }.and_then(|context| context.cast());
        *self.host.borrow_mut() = host;
        kResultOk
    }

    unsafe fn terminate(&self) -> tresult {
        thread_mark("end");
        if let Some(mark) = &self.mark {
            mark.write();
        }
        self.peer.borrow_mut().take();
        self.host.borrow_mut().take();
        kResultOk
    }
}

impl IConnectionPointTrait for Processor {
    unsafe fn connect(&self, other: *mut IConnectionPoint) -> tresult {
        // SAFETY: the host gives a connection point that lives for the call.
        let Some(other) = (unsafe { ComRef::from_raw(other) }) else {
            return kInvalidArgument;
        };
        let Some(host) = &*self.host.borrow() else {
            return kResultFalse;
        };
        let mut class: TUID = IMessage::IID.map(|byte| byte as c_char);
        let mut interface = class;
        let mut made = ptr::null_mut();
        // SAFETY: the ids and the out-pointer live for the call.
        if unsafe { host.createInstance(&mut class, &mut interface, &mut made) } != kResultOk {
            return kResultFalse;
        }
        // SAFETY: the host made an IMessage with one reference for the caller.
        let Some(message) = (unsafe { ComPtr::from_raw(made.cast::<IMessage>()) }) else {
            return kResultFalse;
        };
        *self.peer.borrow_mut() = Some((other.to_com_ptr(), message));
        kResultOk
    }

    unsafe fn disconnect(&self, _other: *mut IConnectionPoint) -> tresult {
        self.peer.borrow_mut().take();
        kResultOk
    }

    unsafe fn notify(&self, _message: *mut IMessage) -> tresult {
        kResultOk
    }
}

fn is_audio(media: MediaType) -> bool {
    media == MediaTypes_::kAudio as MediaType
}

impl IComponentTrait for Processor {
    unsafe fn getControllerClassId(&self, class_id: *mut TUID) -> tresult {
        unsafe { *class_id = CONTROLLER };
        kResultOk
    }

    unsafe fn setIoMode(&self, _mode: IoMode) -> tresult {
        kResultOk
    }

    unsafe fn getBusCount(&self, media: MediaType, _dir: BusDirection) -> i32 {
        i32::from(is_audio(media))
    }

    unsafe fn getBusInfo(
        &self,
        media: MediaType,
        dir: BusDirection,
        index: i32,
        bus: *mut BusInfo,
    ) -> tresult {
        if !is_audio(media) || index != 0 {
            return kInvalidArgument;
        }
        let bus = unsafe { &mut *bus };
        bus.mediaType = media;
        bus.direction = dir;
        bus.channelCount = 2;
        copy_wstring("Stereo", &mut bus.name);
        bus.busType = BusTypes_::kMain as BusType;
        bus.flags = BusInfo_::BusFlags_::kDefaultActive as u32;
        kResultOk
    }

    unsafe fn getRoutingInfo(
        &self,
        _input: *mut RoutingInfo,
        _output: *mut RoutingInfo,
    ) -> tresult {
        kNotImplemented
    }

    unsafe fn activateBus(
        &self,
        _media: MediaType,
        _dir: BusDirection,
        _index: i32,
        _state: TBool,
    ) -> tresult {
        kResultOk
    }

    unsafe fn setActive(&self, state: TBool) -> tresult {
        sleep(self.activate);
        if state != 0 {
            let now = self.values.get(PARAM_DELAY);
            let value = match self.found.take() {
                Some(found) if self.late => found,
                _ => now,
            };
            self.in_use.set(value);
            self.first.set(true);
            // A timed delay is a time: its frames follow the rate it found.
            self.delay_rate.set(self.rate_found.get());
            let scale = if self.timed {
                self.delay_rate.get() / TIMED_DELAY_RATE
            } else {
                1.0
            };
            let frames = value * MAX_DELAY as f64 * scale;
            self.delay.borrow_mut().start(frames.round() as usize);
            self.echo.borrow_mut().start();
        }
        kResultOk
    }

    unsafe fn setState(&self, state: *mut IBStream) -> tresult {
        unsafe { self.values.read(state) }
    }

    unsafe fn getState(&self, state: *mut IBStream) -> tresult {
        unsafe { self.values.write(state) }
    }
}

impl IAudioProcessorTrait for Processor {
    unsafe fn setBusArrangements(
        &self,
        inputs: *mut SpeakerArrangement,
        input_count: i32,
        outputs: *mut SpeakerArrangement,
        output_count: i32,
    ) -> tresult {
        let stereo = input_count == 1
            && output_count == 1
            && unsafe { *inputs == SpeakerArr::kStereo && *outputs == SpeakerArr::kStereo };
        if stereo { kResultTrue } else { kResultFalse }
    }

    unsafe fn getBusArrangement(
        &self,
        _dir: BusDirection,
        index: i32,
        arrangement: *mut SpeakerArrangement,
    ) -> tresult {
        if index != 0 {
            return kInvalidArgument;
        }
        unsafe { *arrangement = SpeakerArr::kStereo };
        kResultOk
    }

    unsafe fn canProcessSampleSize(&self, size: i32) -> tresult {
        if size == SymbolicSampleSizes_::kSample32 as i32 {
            kResultOk
        } else {
            kResultFalse
        }
    }

    unsafe fn getLatencySamples(&self) -> u32 {
        self.delay.borrow().frames as u32
    }

    unsafe fn setupProcessing(&self, setup: *mut ProcessSetup) -> tresult {
        // SAFETY: the host gives a setup that lives for the call.
        let setup = unsafe { &*setup };
        if !self.modes.take(setup) {
            return kResultFalse;
        }
        self.rate.set(setup.sampleRate);
        if self.rate_found.get() == 0.0 {
            self.rate_found.set(setup.sampleRate);
        }
        self.echo.borrow_mut().setup(setup.sampleRate);
        kResultOk
    }

    unsafe fn setProcessing(&self, _state: TBool) -> tresult {
        kResultOk
    }

    unsafe fn process(&self, data: *mut ProcessData) -> tresult {
        let _running = self.mark.as_ref().map(ProcessMark::enter);
        spin(self.cost);
        if self.prints {
            print_line();
        }
        let data = unsafe { &*data };
        // The gain takes each value at its own frame. The gate takes its
        // last value for the full block.
        let mut gain = self.values.get(PARAM_GAIN) as f32;
        let mut gain_points = [(0usize, 0.0f32); 8];
        let mut gain_count = 0;
        // The last Delay value of the block: see `PARAM_DELAY`.
        let mut delay_point = None;
        if let Some(changes) = unsafe { ComRef::from_raw(data.inputParameterChanges) } {
            for index in 0..unsafe { changes.getParameterCount() } {
                let Some(queue) = (unsafe { ComRef::from_raw(changes.getParameterData(index)) })
                else {
                    continue;
                };
                let id = unsafe { queue.getParameterId() };
                for point in 0..unsafe { queue.getPointCount() } {
                    let (mut offset, mut value) = (0, 0.0);
                    if unsafe { queue.getPoint(point, &mut offset, &mut value) } != kResultOk {
                        continue;
                    }
                    self.values.set(id, value);
                    if id == PARAM_GAIN && gain_count < gain_points.len() {
                        gain_points[gain_count] = (offset.max(0) as usize, value as f32);
                        gain_count += 1;
                    }
                    if id == PARAM_DELAY {
                        delay_point = Some(value);
                    }
                }
            }
        }
        // A late copy reads its Delay value in the first block after it
        // turns on, and takes it at the next setActive(1). A timed copy
        // reads its rate there.
        let first = self.first.replace(false);
        if self.timed && first && self.rate.get() != self.delay_rate.get() {
            self.rate_found.set(self.rate.get());
            self.ask_restart();
        }
        if self.late && first {
            let value = self.values.get(PARAM_DELAY);
            self.found.set(Some(value));
            self.check_delay(value);
        } else if let Some(value) = delay_point {
            self.check_delay(value);
        }
        if data.numInputs != 1 || data.numOutputs != 1 || data.numSamples <= 0 {
            return kResultOk;
        }
        let frames = data.numSamples as usize;
        let (input, output) = unsafe { (&*data.inputs, &*data.outputs) };
        if input.numChannels != 2 || output.numChannels != 2 {
            return kResultOk;
        }
        let channel = |buses: &AudioBusBuffers, channel: usize| unsafe {
            *buses.__field0.channelBuffers32.add(channel)
        };
        // A broken copy writes no number and refuses the block: see
        // `PARAM_FAULT` and `EARLY_FAULT_ENV`.
        let fault = self.values.get(PARAM_FAULT);
        let early = self.early.get();
        self.early.set(early.saturating_sub(1));
        if fault >= 0.5 || early > 0 {
            for side in 0..2 {
                // SAFETY: each channel holds the samples of the block, and the
                // checks above found 2 channels on each bus.
                unsafe { slice::from_raw_parts_mut(channel(output, side), frames) }.fill(f32::NAN);
            }
            return kResultFalse;
        }
        let done = if fault >= 0.25 {
            kResultFalse
        } else {
            kResultOk
        };
        if self.values.get(PARAM_BYPASS) >= 0.5 {
            return done;
        }
        // The beat position of the first frame, and the beats per frame.
        let mut clock = None;
        if self.values.get(PARAM_GATE) >= 0.5 && !data.processContext.is_null() {
            let context = unsafe { &*data.processContext };
            let needed = (ProcessContext_::StatesAndFlags_::kTempoValid
                | ProcessContext_::StatesAndFlags_::kProjectTimeMusicValid)
                as u32;
            if context.state & needed == needed {
                clock = Some((
                    context.projectTimeMusic,
                    context.tempo / 60.0 / context.sampleRate,
                ));
            }
        }
        let mut delay = self.delay.borrow_mut();
        let mut echo = self.echo.borrow_mut();
        let mut next_point = 0;
        for frame in 0..frames {
            while next_point < gain_count && gain_points[next_point].0 <= frame {
                gain = gain_points[next_point].1;
                next_point += 1;
            }
            let open = clock
                .is_none_or(|(start, step)| (start + frame as f64 * step).rem_euclid(1.0) < 0.5);
            let level = if open { gain } else { 0.0 };
            // SAFETY: each channel holds the samples of the block, and the
            // checks above found 2 channels on each bus.
            let samples = [0, 1].map(|side| unsafe { *channel(input, side).add(frame) } * level);
            let echoed = echo.pass(samples);
            for (side, sample) in delay.pass(samples).into_iter().enumerate() {
                // SAFETY: as above.
                unsafe { *channel(output, side).add(frame) = sample + echoed[side] };
            }
        }
        done
    }

    unsafe fn getTailSamples(&self) -> u32 {
        self.echo.borrow().ring.len() as u32
    }
}

struct Controller {
    values: Values,
    /// The handler of the host, from `setComponentHandler`.
    handler: RefCell<Option<ComPtr<IComponentHandler>>>,
}

impl Drop for Controller {
    fn drop(&mut self) {
        thread_mark("destroy");
    }
}

impl Class for Controller {
    type Interfaces = (IEditController, IConnectionPoint);
}

/// The processor holds the controller. The controller keeps no processor,
/// so the two objects make no cycle of references. A message from the
/// processor asks for a restart for a new latency: see [`PARAM_DELAY`].
impl IConnectionPointTrait for Controller {
    unsafe fn connect(&self, _other: *mut IConnectionPoint) -> tresult {
        kResultOk
    }

    unsafe fn disconnect(&self, _other: *mut IConnectionPoint) -> tresult {
        kResultOk
    }

    unsafe fn notify(&self, _message: *mut IMessage) -> tresult {
        if let Some(handler) = &*self.handler.borrow() {
            let flags = RestartFlags_::kLatencyChanged as i32;
            // SAFETY: the call takes no pointer.
            unsafe { handler.restartComponent(flags) };
        }
        kResultOk
    }
}

impl IPluginBaseTrait for Controller {
    unsafe fn initialize(&self, _context: *mut FUnknown) -> tresult {
        kResultOk
    }

    unsafe fn terminate(&self) -> tresult {
        kResultOk
    }
}

impl IEditControllerTrait for Controller {
    unsafe fn setComponentState(&self, state: *mut IBStream) -> tresult {
        unsafe { self.values.read(state) }
    }

    unsafe fn setState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }

    unsafe fn getState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }

    unsafe fn getParameterCount(&self) -> i32 {
        5
    }

    unsafe fn getParameterInfo(&self, index: i32, info: *mut ParameterInfo) -> tresult {
        let (id, title, default) = match index {
            0 => (PARAM_GAIN, "Gain", 1.0),
            1 => (PARAM_GATE, "Beat Gate", 0.0),
            2 => (PARAM_BYPASS, "Bypass", 0.0),
            3 => (PARAM_DELAY, "Delay", 0.0),
            4 => (PARAM_FAULT, "Fault", 0.0),
            _ => return kInvalidArgument,
        };
        let info = unsafe { &mut *info };
        info.id = id;
        copy_wstring(title, &mut info.title);
        copy_wstring(title, &mut info.shortTitle);
        copy_wstring("", &mut info.units);
        info.stepCount = i32::from(matches!(id, PARAM_GATE | PARAM_BYPASS));
        info.defaultNormalizedValue = default;
        info.unitId = 0;
        info.flags = ParameterInfo_::ParameterFlags_::kCanAutomate;
        if id == PARAM_BYPASS {
            info.flags |= ParameterInfo_::ParameterFlags_::kIsBypass;
        }
        kResultOk
    }

    unsafe fn getParamStringByValue(&self, id: u32, value: f64, string: *mut String128) -> tresult {
        // The bypass prints words, as the switch of a real plugin does.
        let text = match (id, value >= 0.5) {
            (PARAM_BYPASS, true) => "on".to_owned(),
            (PARAM_BYPASS, false) => "off".to_owned(),
            _ => format!("{value:.2}"),
        };
        copy_wstring(&text, unsafe { &mut *string });
        kResultOk
    }

    unsafe fn getParamValueByString(
        &self,
        _id: u32,
        _string: *mut TChar,
        _value: *mut f64,
    ) -> tresult {
        kNotImplemented
    }

    unsafe fn normalizedParamToPlain(&self, _id: u32, value: f64) -> f64 {
        value
    }

    unsafe fn plainParamToNormalized(&self, _id: u32, value: f64) -> f64 {
        value
    }

    unsafe fn getParamNormalized(&self, id: u32) -> f64 {
        self.values.get(id)
    }

    unsafe fn setParamNormalized(&self, id: u32, value: f64) -> tresult {
        if self.values.set(id, value) {
            kResultOk
        } else {
            kInvalidArgument
        }
    }

    unsafe fn setComponentHandler(&self, handler: *mut IComponentHandler) -> tresult {
        // SAFETY: the host gives a handler that lives for the call, or none.
        let handler = unsafe { ComRef::from_raw(handler) }.map(|handler| handler.to_com_ptr());
        *self.handler.borrow_mut() = handler;
        kResultOk
    }

    unsafe fn createView(&self, _name: *const c_char) -> *mut IPlugView {
        ptr::null_mut()
    }
}

/// One sounding note of the instrument.
struct ToneVoice {
    key: i16,
    id: i32,
    /// Radians for each frame.
    step: f64,
    phase: f64,
    level: f32,
}

/// The process calls in which the instrument drops its notes: the first
/// ones after its start. A real instrument does this for its first 4 calls
/// of 128 frames, so a host runs silent blocks before the first note.
const TONE_DEAF_CALLS: u32 = 4;

/// The instrument loses an event at each multiple of this many frames past
/// the start of a block, as the mda instruments of Steinberg do.
const TONE_LOST_FRAMES: i32 = 16;

/// Parameter values for the instrument fixture, including hidden parameters
/// exposed via `IMidiMapping`.
struct ToneValues {
    gain: AtomicU64,
    modwheel: AtomicU64,
    aftertouch: AtomicU64,
    pitchbend: AtomicU64,
    brightness: AtomicU64,
}

impl ToneValues {
    fn new() -> Self {
        Self {
            gain: AtomicU64::new(1.0f64.to_bits()),
            modwheel: AtomicU64::new(0.0f64.to_bits()),
            aftertouch: AtomicU64::new(0.0f64.to_bits()),
            pitchbend: AtomicU64::new(0.5f64.to_bits()),
            brightness: AtomicU64::new(0.0f64.to_bits()),
        }
    }

    fn slot(&self, id: u32) -> Option<&AtomicU64> {
        match id {
            TONE_PARAM_GAIN => Some(&self.gain),
            TONE_PARAM_MODWHEEL => Some(&self.modwheel),
            TONE_PARAM_AFTERTOUCH => Some(&self.aftertouch),
            TONE_PARAM_PITCHBEND => Some(&self.pitchbend),
            TONE_PARAM_BRIGHTNESS => Some(&self.brightness),
            _ => None,
        }
    }

    fn get(&self, id: u32) -> f64 {
        self.slot(id)
            .map_or(0.0, |slot| f64::from_bits(slot.load(Ordering::Relaxed)))
    }

    fn set(&self, id: u32, value: f64) -> bool {
        match self.slot(id) {
            Some(slot) => {
                slot.store(value.to_bits(), Ordering::Relaxed);
                true
            }
            None => false,
        }
    }
}

/// The instrument: an event input, a stereo output, one sine for each note,
/// and `IMidiMapping` support for mod wheel, aftertouch, pitch bend, and CC 74.
struct Tone {
    values: ToneValues,
    handler: RefCell<Option<ComPtr<IComponentHandler>>>,
    sample_rate: Cell<f64>,
    voices: RefCell<Vec<ToneVoice>>,
    /// The process calls so far: see [`TONE_DEAF_CALLS`].
    calls: Cell<u32>,
    /// The spin of each process call: see [`COST_ENV`].
    cost: Duration,
    /// The sleep of each setActive call: see [`SLOW_ACTIVATE_ENV`].
    activate: Duration,
    /// See [`PROCESS_MARK_ENV`].
    mark: Option<ProcessMark>,
    /// See [`MODE_MARK_ENV`] and [`REALTIME_ONLY_ENV`].
    modes: Modes,
}

impl Drop for Tone {
    fn drop(&mut self) {
        thread_mark("destroy");
    }
}

impl Tone {
    fn new() -> Self {
        Self {
            values: ToneValues::new(),
            handler: RefCell::new(None),
            sample_rate: Cell::new(48_000.0),
            // Room for a note on each key, with no allocation in the audio
            // call.
            voices: RefCell::new(Vec::with_capacity(128)),
            calls: Cell::new(0),
            cost: process_cost(),
            activate: activate_time(),
            mark: ProcessMark::new(),
            modes: Modes::new(),
        }
    }

    fn apply(&self, event: &Event) {
        let mut voices = self.voices.borrow_mut();
        if event.r#type == Event_::EventTypes_::kNoteOnEvent as u16 {
            let note = unsafe { event.__field0.noteOn };
            let pitch = f64::from(note.pitch) + f64::from(note.tuning) / 100.0;
            let hertz = 440.0 * ((pitch - 69.0) / 12.0).exp2();
            if voices.len() < voices.capacity() {
                voices.push(ToneVoice {
                    key: note.pitch,
                    id: note.noteId,
                    step: std::f64::consts::TAU * hertz / self.sample_rate.get(),
                    phase: 0.0,
                    level: note.velocity * TONE_LEVEL,
                });
            }
        } else if event.r#type == Event_::EventTypes_::kNoteOffEvent as u16 {
            // Some synths end each note on the key, and some end each note
            // with the id.
            let end = unsafe { event.__field0.noteOff };
            voices.retain(|voice| voice.key != end.pitch && voice.id != end.noteId);
        }
    }
}

impl Class for Tone {
    type Interfaces = (IComponent, IAudioProcessor, IEditController, IMidiMapping);
}

impl IPluginBaseTrait for Tone {
    unsafe fn initialize(&self, _context: *mut FUnknown) -> tresult {
        if std::env::var_os(BROKEN_TONE_ENV).is_some() {
            return kResultFalse;
        }
        slow_load(SLOW_CLASS_ENV);
        kResultOk
    }

    unsafe fn terminate(&self) -> tresult {
        thread_mark("end");
        if let Some(mark) = &self.mark {
            mark.write();
        }
        kResultOk
    }
}

impl IComponentTrait for Tone {
    unsafe fn getControllerClassId(&self, _class_id: *mut TUID) -> tresult {
        kNotImplemented
    }

    unsafe fn setIoMode(&self, _mode: IoMode) -> tresult {
        kResultOk
    }

    unsafe fn getBusCount(&self, media: MediaType, dir: BusDirection) -> i32 {
        // One event input and one audio output.
        i32::from(is_audio(media) != (dir == BusDirections_::kInput as BusDirection))
    }

    unsafe fn getBusInfo(
        &self,
        media: MediaType,
        dir: BusDirection,
        index: i32,
        bus: *mut BusInfo,
    ) -> tresult {
        if index != 0 || unsafe { self.getBusCount(media, dir) } == 0 {
            return kInvalidArgument;
        }
        let bus = unsafe { &mut *bus };
        bus.mediaType = media;
        bus.direction = dir;
        bus.channelCount = if is_audio(media) { 2 } else { 1 };
        copy_wstring("Main", &mut bus.name);
        bus.busType = BusTypes_::kMain as BusType;
        bus.flags = BusInfo_::BusFlags_::kDefaultActive as u32;
        kResultOk
    }

    unsafe fn getRoutingInfo(
        &self,
        _input: *mut RoutingInfo,
        _output: *mut RoutingInfo,
    ) -> tresult {
        kNotImplemented
    }

    unsafe fn activateBus(
        &self,
        _media: MediaType,
        _dir: BusDirection,
        _index: i32,
        _state: TBool,
    ) -> tresult {
        kResultOk
    }

    unsafe fn setActive(&self, _state: TBool) -> tresult {
        sleep(self.activate);
        kResultOk
    }

    unsafe fn setState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }

    unsafe fn getState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }
}

impl IAudioProcessorTrait for Tone {
    unsafe fn setBusArrangements(
        &self,
        _inputs: *mut SpeakerArrangement,
        input_count: i32,
        outputs: *mut SpeakerArrangement,
        output_count: i32,
    ) -> tresult {
        let stereo =
            input_count == 0 && output_count == 1 && unsafe { *outputs == SpeakerArr::kStereo };
        if stereo { kResultTrue } else { kResultFalse }
    }

    unsafe fn getBusArrangement(
        &self,
        dir: BusDirection,
        index: i32,
        arrangement: *mut SpeakerArrangement,
    ) -> tresult {
        if index != 0 || dir != BusDirections_::kOutput as BusDirection {
            return kInvalidArgument;
        }
        unsafe { *arrangement = SpeakerArr::kStereo };
        kResultOk
    }

    unsafe fn canProcessSampleSize(&self, size: i32) -> tresult {
        if size == SymbolicSampleSizes_::kSample32 as i32 {
            kResultOk
        } else {
            kResultFalse
        }
    }

    unsafe fn getLatencySamples(&self) -> u32 {
        0
    }

    unsafe fn setupProcessing(&self, setup: *mut ProcessSetup) -> tresult {
        // SAFETY: the host gives a setup that lives for the call.
        let setup = unsafe { &*setup };
        if !self.modes.take(setup) {
            return kResultFalse;
        }
        self.sample_rate.set(setup.sampleRate);
        kResultOk
    }

    unsafe fn setProcessing(&self, _state: TBool) -> tresult {
        kResultOk
    }

    unsafe fn process(&self, data: *mut ProcessData) -> tresult {
        let _running = self.mark.as_ref().map(ProcessMark::enter);
        spin(self.cost);
        let data = unsafe { &*data };
        if data.numOutputs != 1 || data.numSamples <= 0 {
            return kResultOk;
        }
        let frames = data.numSamples as usize;
        let output = unsafe { &*data.outputs };
        if output.numChannels != 2 {
            return kResultOk;
        }
        let (left, right) = unsafe {
            (
                slice::from_raw_parts_mut(*output.__field0.channelBuffers32, frames),
                slice::from_raw_parts_mut(*output.__field0.channelBuffers32.add(1), frames),
            )
        };
        let mut gain = self.values.get(TONE_PARAM_GAIN) as f32;
        let mut modwheel = self.values.get(TONE_PARAM_MODWHEEL) as f32;
        let mut aftertouch = self.values.get(TONE_PARAM_AFTERTOUCH) as f32;
        let mut pitchbend = self.values.get(TONE_PARAM_PITCHBEND);
        let mut brightness = self.values.get(TONE_PARAM_BRIGHTNESS) as f32;
        let mut points = [(0usize, 0u32, 0.0f64); 32];
        let mut point_count = 0usize;
        if let Some(changes) = unsafe { ComRef::from_raw(data.inputParameterChanges) } {
            for index in 0..unsafe { changes.getParameterCount() } {
                let Some(queue) = (unsafe { ComRef::from_raw(changes.getParameterData(index)) })
                else {
                    continue;
                };
                let id = unsafe { queue.getParameterId() };
                for point in 0..unsafe { queue.getPointCount() } {
                    let (mut offset, mut value) = (0, 0.0);
                    if unsafe { queue.getPoint(point, &mut offset, &mut value) } != kResultOk {
                        continue;
                    }
                    self.values.set(id, value);
                    if point_count < points.len() {
                        points[point_count] = (offset.max(0) as usize, id, value);
                        point_count += 1;
                    }
                }
            }
        }
        points[..point_count].sort_unstable_by_key(|point| point.0);
        let mut next_point = 0usize;
        let events = unsafe { ComRef::from_raw(data.inputEvents) };
        let calls = self.calls.get();
        self.calls.set(calls.saturating_add(1));
        let count = events
            .as_ref()
            .filter(|_| calls >= TONE_DEAF_CALLS)
            .map_or(0, |events| unsafe { events.getEventCount() });
        let mut next = 0;
        for frame in 0..frames {
            while next_point < point_count && points[next_point].0 <= frame {
                let (_, id, value) = points[next_point];
                match id {
                    TONE_PARAM_GAIN => gain = value as f32,
                    TONE_PARAM_MODWHEEL => modwheel = value as f32,
                    TONE_PARAM_AFTERTOUCH => aftertouch = value as f32,
                    TONE_PARAM_PITCHBEND => pitchbend = value,
                    TONE_PARAM_BRIGHTNESS => brightness = value as f32,
                    _ => {}
                }
                next_point += 1;
            }
            // Each event takes effect at its own frame.
            while next < count {
                let mut event: Event = unsafe { std::mem::zeroed() };
                let events = events.as_ref().expect("event list");
                if unsafe { events.getEvent(next, &mut event) } != kResultOk
                    || event.sampleOffset as usize > frame
                {
                    break;
                }
                if event.sampleOffset == 0 || event.sampleOffset % TONE_LOST_FRAMES != 0 {
                    self.apply(&event);
                }
                next += 1;
            }
            let level_scale = gain * (1.0 + modwheel) * (1.0 + 0.5 * aftertouch);
            let bend_ratio = if (pitchbend - 0.5).abs() < 1e-12 {
                1.0
            } else {
                (((pitchbend - 0.5) * 4.0) / 12.0).exp2()
            };
            let mut sample = 0.0;
            for voice in self.voices.borrow_mut().iter_mut() {
                let fundamental = voice.phase.sin() as f32;
                let harmonic = if brightness != 0.0 {
                    brightness * 0.5 * (2.0 * voice.phase).sin() as f32
                } else {
                    0.0
                };
                sample += (fundamental + harmonic) * voice.level * level_scale;
                voice.phase += voice.step * bend_ratio;
            }
            left[frame] = sample;
            right[frame] = sample;
        }
        kResultOk
    }

    unsafe fn getTailSamples(&self) -> u32 {
        0
    }
}

impl IEditControllerTrait for Tone {
    unsafe fn setComponentState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }

    unsafe fn setState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }

    unsafe fn getState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }

    unsafe fn getParameterCount(&self) -> i32 {
        5
    }

    unsafe fn getParameterInfo(&self, index: i32, info: *mut ParameterInfo) -> tresult {
        let (id, title, default, hidden) = match index {
            0 => (TONE_PARAM_GAIN, "Gain", 1.0, false),
            1 => (TONE_PARAM_MODWHEEL, "Mod Wheel", 0.0, true),
            2 => (TONE_PARAM_AFTERTOUCH, "Aftertouch", 0.0, true),
            3 => (TONE_PARAM_PITCHBEND, "Pitch Bend", 0.5, true),
            4 => (TONE_PARAM_BRIGHTNESS, "Brightness", 0.0, false),
            _ => return kInvalidArgument,
        };
        let info = unsafe { &mut *info };
        info.id = id;
        copy_wstring(title, &mut info.title);
        copy_wstring(title, &mut info.shortTitle);
        copy_wstring("", &mut info.units);
        info.stepCount = 0;
        info.defaultNormalizedValue = default;
        info.unitId = 0;
        info.flags = ParameterInfo_::ParameterFlags_::kCanAutomate;
        if hidden {
            info.flags |= ParameterInfo_::ParameterFlags_::kIsHidden;
        }
        kResultOk
    }

    unsafe fn getParamStringByValue(
        &self,
        _id: u32,
        value: f64,
        string: *mut String128,
    ) -> tresult {
        copy_wstring(&format!("{value:.2}"), unsafe { &mut *string });
        kResultOk
    }

    unsafe fn getParamValueByString(
        &self,
        _id: u32,
        _string: *mut TChar,
        _value: *mut f64,
    ) -> tresult {
        kNotImplemented
    }

    unsafe fn normalizedParamToPlain(&self, _id: u32, value: f64) -> f64 {
        value
    }

    unsafe fn plainParamToNormalized(&self, _id: u32, value: f64) -> f64 {
        value
    }

    unsafe fn getParamNormalized(&self, id: u32) -> f64 {
        self.values.get(id)
    }

    unsafe fn setParamNormalized(&self, id: u32, value: f64) -> tresult {
        if self.values.set(id, value) {
            kResultOk
        } else {
            kInvalidArgument
        }
    }

    unsafe fn setComponentHandler(&self, handler: *mut IComponentHandler) -> tresult {
        let handler = unsafe { ComRef::from_raw(handler) }.map(|handler| handler.to_com_ptr());
        *self.handler.borrow_mut() = handler;
        kResultOk
    }

    unsafe fn createView(&self, _name: *const c_char) -> *mut IPlugView {
        ptr::null_mut()
    }
}

impl IMidiMappingTrait for Tone {
    unsafe fn getMidiControllerAssignment(
        &self,
        bus_index: int32,
        channel: int16,
        midi_controller_number: CtrlNumber,
        id: *mut ParamID,
    ) -> tresult {
        if bus_index != 0 || channel != 0 || id.is_null() {
            return kResultFalse;
        }
        let mapped = match midi_controller_number as u32 {
            1 => Some(TONE_PARAM_MODWHEEL),
            74 => Some(TONE_PARAM_BRIGHTNESS),
            128 => Some(TONE_PARAM_AFTERTOUCH),
            129 => Some(TONE_PARAM_PITCHBEND),
            _ => None,
        };
        let Some(param_id) = mapped else {
            return kResultFalse;
        };
        // SAFETY: `id` was checked non-null above and is the host's out-pointer.
        unsafe { *id = param_id };
        kResultOk
    }
}

struct Factory;

impl Class for Factory {
    type Interfaces = (IPluginFactory2,);
}

/// The classes of the bundle: the class id, the category, the name and the
/// subcategories.
const CLASSES: [(TUID, &str, &str, &str); 3] = [
    (PROCESSOR, "Audio Module Class", NAME, "Fx"),
    (CONTROLLER, "Component Controller Class", NAME, ""),
    (TONE, "Audio Module Class", TONE_NAME, "Instrument|Synth"),
];

impl IPluginFactory2Trait for Factory {
    unsafe fn getClassInfo2(&self, index: i32, info: *mut PClassInfo2) -> tresult {
        let Some((cid, category, name, kinds)) = CLASSES.get(index as usize) else {
            return kInvalidArgument;
        };
        let info = unsafe { &mut *info };
        info.cid = *cid;
        info.cardinality = PClassInfo_::ClassCardinality_::kManyInstances as int32;
        copy_cstring(category, &mut info.category);
        copy_cstring(name, &mut info.name);
        info.classFlags = 0;
        copy_cstring(kinds, &mut info.subCategories);
        copy_cstring("rustel", &mut info.vendor);
        copy_cstring("1", &mut info.version);
        copy_cstring("VST 3.7", &mut info.sdkVersion);
        kResultOk
    }
}

impl IPluginFactoryTrait for Factory {
    unsafe fn getFactoryInfo(&self, info: *mut PFactoryInfo) -> tresult {
        let info = unsafe { &mut *info };
        copy_cstring("rustel", &mut info.vendor);
        copy_cstring("", &mut info.url);
        copy_cstring("", &mut info.email);
        info.flags = PFactoryInfo_::FactoryFlags_::kUnicode as int32;
        kResultOk
    }

    unsafe fn countClasses(&self) -> i32 {
        CLASSES.len() as i32
    }

    unsafe fn getClassInfo(&self, index: i32, info: *mut PClassInfo) -> tresult {
        let Some((cid, category, name, _)) = CLASSES.get(index as usize) else {
            return kInvalidArgument;
        };
        let info = unsafe { &mut *info };
        info.cid = *cid;
        info.cardinality = PClassInfo_::ClassCardinality_::kManyInstances as int32;
        copy_cstring(category, &mut info.category);
        copy_cstring(name, &mut info.name);
        kResultOk
    }

    unsafe fn createInstance(
        &self,
        cid: FIDString,
        iid: FIDString,
        obj: *mut *mut c_void,
    ) -> tresult {
        let instance = match unsafe { *(cid as *const TUID) } {
            PROCESSOR => {
                thread_mark("make");
                ComWrapper::new(Processor::new()).to_com_ptr::<FUnknown>()
            }
            CONTROLLER => ComWrapper::new(Controller {
                values: Values::new(),
                handler: RefCell::new(None),
            })
            .to_com_ptr::<FUnknown>(),
            TONE => {
                thread_mark("make");
                ComWrapper::new(Tone::new()).to_com_ptr::<FUnknown>()
            }
            _ => None,
        };
        let Some(instance) = instance else {
            return kInvalidArgument;
        };
        let unknown = instance.as_ptr();
        unsafe { ((*(*unknown).vtbl).queryInterface)(unknown, iid as *const TUID, obj) }
    }
}

#[cfg(windows)]
#[unsafe(no_mangle)]
extern "system" fn InitDll() -> bool {
    true
}

#[cfg(windows)]
#[unsafe(no_mangle)]
extern "system" fn ExitDll() -> bool {
    true
}

#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
extern "system" fn bundleEntry(_bundle: *mut c_void) -> bool {
    true
}

#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
extern "system" fn bundleExit() -> bool {
    true
}

#[cfg(all(unix, not(target_os = "macos")))]
#[unsafe(no_mangle)]
extern "system" fn ModuleEntry(_library: *mut c_void) -> bool {
    true
}

#[cfg(all(unix, not(target_os = "macos")))]
#[unsafe(no_mangle)]
extern "system" fn ModuleExit() -> bool {
    true
}

/// With this variable set, the plugin stops its process at its load, as a
/// plugin with a fault does.
pub const ABORT_ENV: &str = "RUSTEL_VST3_FIXTURE_ABORT";

/// With this variable set to a number, the load of the plugin takes that
/// many milliseconds more, as the load of a large plugin does.
pub const SLOW_ENV: &str = "RUSTEL_VST3_FIXTURE_SLOW";

/// With this variable set to a number, each new copy of the effect and the
/// instrument takes that many milliseconds more in each setActive call, as
/// a large plugin does when it turns on or off. The copy reads the variable
/// at its creation.
pub const SLOW_ACTIVATE_ENV: &str = "RUSTEL_VST3_FIXTURE_SLOW_ACTIVATE";

/// With this variable set to a number, each new copy of the effect adds
/// its input of that many milliseconds before to its output, after the
/// gain, one time, as an echo. The copy gives that time as its tail.
pub const ECHO_ENV: &str = "RUSTEL_VST3_FIXTURE_ECHO";

/// With this variable set, each new copy of the effect writes no number
/// and refuses its first [`EARLY_FAULT_BLOCKS`] blocks, as a plugin that
/// does its setup in its first blocks. The host runs more silent blocks
/// than that at a build. The copy reads the variable at its creation.
pub const EARLY_FAULT_ENV: &str = "RUSTEL_VST3_FIXTURE_EARLY_FAULT";
/// The blocks of [`EARLY_FAULT_ENV`].
pub const EARLY_FAULT_BLOCKS: u32 = 4;

/// With this variable set to a number, the start of each audio class of
/// the plugin takes that many milliseconds more, as each class of a large
/// bundle does at its own load. The class of the controller adds none.
pub const SLOW_CLASS_ENV: &str = "RUSTEL_VST3_FIXTURE_SLOW_CLASS";

/// With this variable set, the plugin prints on the standard output at its
/// load and in each audio block of the effect, as a plugin with debug text
/// does.
pub const PRINT_ENV: &str = "RUSTEL_VST3_FIXTURE_PRINT";

/// With this variable set, the instrument does not start, as a plugin with
/// no licence sometimes does. The effect of the bundle still loads.
pub const BROKEN_TONE_ENV: &str = "RUSTEL_VST3_FIXTURE_BROKEN_TONE";

/// With this variable set to a path, the plugin appends one line to the
/// file for each audio class it creates, each one it ends at `terminate`,
/// and each object the final release destroys: `make main` when the
/// system's main thread runs the call, `make other` when another thread
/// does, and the same for `end` and `destroy`. The plugin host's tests
/// read the lines, so the variable is set for a test process only.
pub const THREAD_MARK_ENV: &str = "RUSTEL_VST3_FIXTURE_MARK_THREAD";

/// With this variable set to a number, each process call of the effect and
/// the instrument spins that many microseconds, as the call of a heavy
/// plugin does.
pub const COST_ENV: &str = "RUSTEL_VST3_FIXTURE_COST";

/// With this variable set to a path, each copy of the effect and the
/// instrument notes the thread of each process call, 16 threads at most,
/// and whether a call started while another call of the copy ran. At
/// `terminate` the copy appends one line to the file:
/// `process threads 2, overlap no`, or `overlap yes`. The plugin host's
/// tests read the line.
pub const PROCESS_MARK_ENV: &str = "RUSTEL_VST3_FIXTURE_MARK_PROCESS";

/// With this variable set to a path, each copy of the effect and the
/// instrument appends one line to the file at each setupProcessing call:
/// `setup offline` for the offline mode of a render, `setup realtime` for
/// each other mode. The copy reads the variable at its creation.
pub const MODE_MARK_ENV: &str = "RUSTEL_VST3_FIXTURE_MARK_MODE";

/// With this variable set, each copy of the effect and the instrument
/// refuses the offline mode at setupProcessing, as a plugin with no offline
/// mode does. The copy reads the variable at its creation.
pub const REALTIME_ONLY_ENV: &str = "RUSTEL_VST3_FIXTURE_REALTIME_ONLY";

/// With this variable set, each copy of the effect finds its Delay value in
/// the first block after it turns on, as a plugin that finds its latency in
/// its first blocks does. A setActive(1) takes the value that the first
/// block after the setActive(1) before it found, and that block asks for a
/// restart when it finds a value other than the delay in use. So the copy
/// reports a new latency after one restart and one block more. The copy
/// reads the variable at its creation.
pub const LATE_LATENCY_ENV: &str = "RUSTEL_VST3_FIXTURE_LATE_LATENCY";

/// With this variable set, each copy of the effect keeps its delay as a
/// time: the Delay value times 4096 frames at [`TIMED_DELAY_RATE`], 4096
/// frames at most at the rate in use. The copy finds a new rate in the first
/// block after it turns on, as a plugin that sets itself up in its first
/// blocks does: that block asks for a restart, and the next setActive(1)
/// takes the delay at the new rate. The first setup gives the rate with no
/// restart. The copy reads the variable at its creation.
pub const RATE_LATENCY_ENV: &str = "RUSTEL_VST3_FIXTURE_RATE_LATENCY";
/// The rate of the frames of a timed delay: see [`RATE_LATENCY_ENV`].
pub const TIMED_DELAY_RATE: f64 = 48_000.0;

/// The process modes of one copy: see [`MODE_MARK_ENV`] and
/// [`REALTIME_ONLY_ENV`]. Read one time, with the plugin.
struct Modes {
    mark: Option<PathBuf>,
    realtime_only: bool,
}

impl Modes {
    fn new() -> Self {
        Self {
            mark: std::env::var_os(MODE_MARK_ENV).map(PathBuf::from),
            realtime_only: std::env::var_os(REALTIME_ONLY_ENV).is_some(),
        }
    }

    /// Marks the mode of a setup, and gives true when the copy takes it.
    fn take(&self, setup: &ProcessSetup) -> bool {
        let offline = setup.processMode == ProcessModes_::kOffline as i32;
        if let Some(file) = &self.mark {
            let mode = if offline { "offline" } else { "realtime" };
            append_line(file, &format!("setup {mode}"));
        }
        !(offline && self.realtime_only)
    }
}

/// Writes the mark of one moment of the lifecycle, naming the thread that
/// runs it.
fn thread_mark(step: &str) {
    let Some(mark) = std::env::var_os(THREAD_MARK_ENV) else {
        return;
    };
    let thread = if on_the_main_thread() {
        "main"
    } else {
        "other"
    };
    append_line(Path::new(&mark), &format!("{step} {thread}"));
}

/// Appends one line to a mark file. A file that does not open gets no line.
fn append_line(file: &Path, line: &str) {
    use std::io::Write as _;
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
    else {
        return;
    };
    let _ = writeln!(file, "{line}");
}

/// The spin of each process call of a new copy: see [`COST_ENV`].
fn process_cost() -> Duration {
    let micros = std::env::var(COST_ENV)
        .ok()
        .and_then(|text| text.parse().ok());
    Duration::from_micros(micros.unwrap_or(0))
}

/// The sleep of each setActive call of a new copy: see
/// [`SLOW_ACTIVATE_ENV`].
fn activate_time() -> Duration {
    let millis = std::env::var(SLOW_ACTIVATE_ENV)
        .ok()
        .and_then(|text| text.parse().ok());
    Duration::from_millis(millis.unwrap_or(0))
}

/// Sleeps for `time`, as a plugin that turns on or off slowly. No time
/// sleeps nothing.
fn sleep(time: Duration) {
    if !time.is_zero() {
        std::thread::sleep(time);
    }
}

/// Spins for `cost`, as a plugin with that much work in each call.
fn spin(cost: Duration) {
    let start = Instant::now();
    while start.elapsed() < cost {
        std::hint::spin_loop();
    }
}

/// The threads of the process calls of one copy: see [`PROCESS_MARK_ENV`].
/// The record holds atomics only, so it stays true when two threads run
/// one copy at the same time. On Linux and macOS the first call on a thread
/// allocates thread storage: see [`thread_number`]. No other call
/// allocates.
struct ProcessMark {
    file: PathBuf,
    /// The number of each thread that ran a process call, 0 in a free
    /// place.
    threads: [AtomicU64; 16],
    /// The process calls that run now.
    running: AtomicU32,
    overlap: AtomicBool,
}

impl ProcessMark {
    /// The mark of a new copy, when the variable names a file.
    fn new() -> Option<Self> {
        Some(Self {
            file: std::env::var_os(PROCESS_MARK_ENV)?.into(),
            threads: Default::default(),
            running: AtomicU32::new(0),
            overlap: AtomicBool::new(false),
        })
    }

    /// Notes a process call on the calling thread. The call ends when the
    /// value drops.
    fn enter(&self) -> InProcess<'_> {
        // Each change of one atomic reads the last value: a call that
        // starts before another call ends reads its count.
        if self.running.fetch_add(1, Ordering::Relaxed) > 0 {
            self.overlap.store(true, Ordering::Relaxed);
        }
        let thread = thread_number();
        for place in &self.threads {
            match place.compare_exchange(0, thread, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => break,
                Err(known) if known == thread => break,
                Err(_) => {}
            }
        }
        InProcess(&self.running)
    }

    /// Appends the line of the copy to the file. The plugin thread runs
    /// this after the last process call: the copy came back to it through
    /// a channel, so the reads see each call.
    fn write(&self) {
        let taken = |place: &&AtomicU64| place.load(Ordering::Relaxed) != 0;
        let threads = self.threads.iter().filter(taken).count();
        let overlap = if self.overlap.load(Ordering::Relaxed) {
            "yes"
        } else {
            "no"
        };
        append_line(
            &self.file,
            &format!("process threads {threads}, overlap {overlap}"),
        );
    }
}

/// A process call that runs: see [`ProcessMark::enter`].
struct InProcess<'a>(&'a AtomicU32);

impl Drop for InProcess<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A number for the calling thread, from 1. A number never comes again,
/// also after its thread ends. The value lives in the thread storage of
/// the plugin library. On Windows the system makes that storage before the
/// first call, so the call allocates nothing. On Linux and macOS the system
/// allocates it at its first use on each thread.
fn thread_number() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    thread_local! {
        static NUMBER: Cell<u64> = const { Cell::new(0) };
    }
    NUMBER.with(|number| {
        if number.get() == 0 {
            number.set(NEXT.fetch_add(1, Ordering::Relaxed));
        }
        number.get()
    })
}

/// True when the system's main thread runs this call.
#[cfg(target_os = "macos")]
fn on_the_main_thread() -> bool {
    unsafe extern "C" {
        fn pthread_main_np() -> i32;
    }
    // SAFETY: the call reads nothing but the calling thread.
    unsafe { pthread_main_np() != 0 }
}

/// The other systems have no thread to name: the host puts no step of the
/// plugin lifecycle on their main thread.
#[cfg(not(target_os = "macos"))]
fn on_the_main_thread() -> bool {
    false
}

/// Sleeps the number of milliseconds the variable names, when it names a
/// number: a slow load, of the whole factory or of one class.
fn slow_load(name: &str) {
    let Some(millis) = std::env::var(name).ok().and_then(|text| text.parse().ok()) else {
        return;
    };
    std::thread::sleep(std::time::Duration::from_millis(millis));
}

/// One line through the standard library and one through the C runtime. On
/// Windows the two have a path of their own to the standard output.
#[allow(clippy::print_stdout, reason = "the fixture tests both output paths")]
fn print_line() {
    unsafe extern "C" {
        fn puts(text: *const c_char) -> i32;
    }
    println!("rustel fixture prints");
    // SAFETY: the text ends with a zero byte.
    unsafe { puts(c"rustel fixture prints".as_ptr()) };
}

#[unsafe(no_mangle)]
extern "system" fn GetPluginFactory() -> *mut IPluginFactory {
    if std::env::var_os(ABORT_ENV).is_some() {
        std::process::abort();
    }
    if std::env::var_os(PRINT_ENV).is_some() {
        print_line();
    }
    slow_load(SLOW_ENV);
    ComWrapper::new(Factory)
        .to_com_ptr::<IPluginFactory2>()
        .map(|factory| factory.upcast::<IPluginFactory>())
        .map_or(ptr::null_mut(), |factory| factory.into_raw())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustel_audio::tripwire::{self, TripwireAlloc, Violations};

    #[global_allocator]
    static ALLOCATOR: TripwireAlloc = TripwireAlloc;

    /// Calls in turn mark no overlap, and a thread counts one time. A call
    /// that starts while another call runs marks an overlap.
    #[test]
    fn a_call_inside_another_call_marks_an_overlap() {
        let mark = ProcessMark {
            file: PathBuf::new(),
            threads: Default::default(),
            running: AtomicU32::new(0),
            overlap: AtomicBool::new(false),
        };
        let elsewhere = || std::thread::scope(|scope| drop(scope.spawn(|| drop(mark.enter()))));
        drop(mark.enter());
        drop(mark.enter());
        elsewhere();
        assert!(!mark.overlap.load(Ordering::Relaxed));
        let running = mark.enter();
        elsewhere();
        drop(running);
        assert!(mark.overlap.load(Ordering::Relaxed));
        let taken = |place: &&AtomicU64| place.load(Ordering::Relaxed) != 0;
        assert_eq!(mark.threads.iter().filter(taken).count(), 3);
    }

    /// A delay of 0 gives each frame back at once. A delay gives each frame
    /// back after its frames, with silence first. A new start empties the
    /// ring, and a delay stops at the longest delay. A pass allocates and
    /// frees nothing, also when the ring turns.
    #[test]
    fn the_delay_gives_each_frame_back_after_its_frames() {
        let run = |delay: &mut Delay, values: &[f32]| -> Vec<[f32; 2]> {
            values
                .iter()
                .map(|value| delay.pass([*value, -value]))
                .collect()
        };
        let mut delay = Delay::new();
        assert_eq!(run(&mut delay, &[1.0]), [[1.0, -1.0]]);
        delay.start(2);
        let out = run(&mut delay, &[1.0, 2.0, 3.0]);
        assert_eq!(out, [[0.0, 0.0], [0.0, 0.0], [1.0, -1.0]]);
        // The ring holds 2 frames, and the next place is not the first.
        delay.start(1);
        assert_eq!(run(&mut delay, &[4.0, 5.0]), [[0.0, 0.0], [4.0, -4.0]]);
        delay.start(MAX_DELAY + 1);
        let out = run(&mut delay, &[1.0; MAX_DELAY + 1]);
        assert!(out[..MAX_DELAY].iter().all(|frame| *frame == [0.0, 0.0]));
        assert_eq!(out[MAX_DELAY], [1.0, -1.0]);
        delay.start(1024);
        let before = Violations::capture();
        let last = tripwire::audio_scope(|| {
            let mut last = [0.0; 2];
            for frame in 0..2048 {
                last = delay.pass([frame as f32, -(frame as f32)]);
            }
            last
        });
        let delta = Violations::capture().since(before);
        assert!(delta.clean(), "the delay allocated or freed: {delta:?}");
        assert_eq!(last, [1023.0, -1023.0]);
    }
}
