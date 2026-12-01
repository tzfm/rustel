/*
pipewire.rs - Native Linux PipeWire MIDI discovery, output, and input backend
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

//! PipeWire MIDI ports, through `libpipewire-0.3.so.0` loaded at run time.
//!
//! This reaches the ports that the ALSA sequencer does not list: native
//! PipeWire clients, JACK clients and Bluetooth MIDI.

mod abi;
mod cycle;
mod pod;
mod registry;
mod ring;
mod state;

use std::cell::{Cell, UnsafeCell};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::time::{Duration, Instant};

use abi::{
    PW_DIRECTION_INPUT, PW_DIRECTION_OUTPUT, PW_FACTORY_LINK_CSTR, PW_FILTER_FLAG_NONE,
    PW_FILTER_FLAG_RT_PROCESS, PW_FILTER_PORT_FLAG_MAP_BUFFERS, PW_FILTER_STATE_ERROR,
    PW_FILTER_STATE_UNCONNECTED, PW_ID_ANY, PW_ID_CORE, PW_LINK_STATE_INIT, PW_LINK_STATE_PAUSED,
    PW_TYPE_INTERFACE_LINK_CSTR, PW_VERSION_CORE_EVENTS, PW_VERSION_FILTER_EVENTS, PW_VERSION_LINK,
    PW_VERSION_LINK_EVENTS, PW_VERSION_PROXY_EVENTS, PW_VERSION_REGISTRY_EVENTS, PwApi, PwBuffer,
    PwContext, PwCore, PwCoreEvents, PwFilter, PwFilterEvents, PwLinkEvents, PwLinkInfo, PwProxy,
    PwProxyEvents, PwRegistry, PwRegistryEvents, PwThreadLoop, SpaChunk, SpaDict, SpaDictItem,
    SpaHook, SpaIoPosition, core_add_listener, core_create_object, core_get_registry, core_sync,
    load_api, make_properties, registry_add_listener, silence_log, spa_hook_remove, to_cstring,
};
use cycle::{ClockPair, Cycle};
use pod::{MidiSequenceWriter, for_each_midi_control};
pub(crate) use registry::{PipeWirePort, Registry};
use ring::{MAX_FRAME_BYTES, OutputQueue, PushError};
pub(crate) use state::Failure;
use state::{
    CallbackState, ConnectionState, Waker, core_done, core_error, registry_global,
    registry_global_remove,
};

use crate::input::{MidiEvent, dispatch};
use crate::{MidiPort, PortDirection};

/// How long the server has to answer a scan, or to make a port usable.
const SETUP_LIMIT: Duration = Duration::from_secs(2);

/// How long a closing output waits for its last messages. A shutdown gives
/// its senders 500 ms, and the teardown needs the rest.
const FLUSH_LIMIT: Duration = Duration::from_millis(400);

/// Size of the private buffer that one cycle's output is built in.
const SEQUENCE_BYTES: usize = 16_384;

static CORE_EVENTS: PwCoreEvents = PwCoreEvents {
    version: PW_VERSION_CORE_EVENTS,
    info: None,
    done: Some(core_done),
    ping: None,
    error: Some(core_error),
    remove_id: None,
    bound_id: None,
    add_mem: None,
    remove_mem: None,
    bound_props: None,
};

static REGISTRY_EVENTS: PwRegistryEvents = PwRegistryEvents {
    version: PW_VERSION_REGISTRY_EVENTS,
    global: Some(registry_global),
    global_remove: Some(registry_global_remove),
};

/// Holds a thread loop's lock. It must drop before its connection does.
struct LoopLock {
    api: &'static PwApi,
    thread_loop: *mut PwThreadLoop,
}

impl Drop for LoopLock {
    fn drop(&mut self) {
        // SAFETY: the lock is held, and the loop outlives the guard.
        unsafe { (self.api.pw_thread_loop_unlock)(self.thread_loop) };
    }
}

/// A connection to the PipeWire server and the thread loop that serves it.
struct Connection {
    api: &'static PwApi,
    thread_loop: *mut PwThreadLoop,
    context: *mut PwContext,
    core: *mut PwCore,
    registry: *mut PwRegistry,
    state: CallbackState<ConnectionState>,
}

impl Connection {
    fn open(name: &CStr) -> Result<Self, String> {
        let api = load_api().ok_or("libpipewire-0.3.so.0 is not available")?;
        // SAFETY: each object is checked before use, and `Drop` destroys the
        // ones that exist. The loop is locked after it starts, and the guard
        // drops before the connection.
        unsafe {
            let thread_loop = (api.pw_thread_loop_new)(name.as_ptr(), ptr::null());
            if thread_loop.is_null() {
                return Err("could not create a PipeWire thread loop".into());
            }
            let waker = Waker {
                signal: api.pw_thread_loop_signal,
                thread_loop,
            };
            let mut connection = Self {
                api,
                thread_loop,
                context: ptr::null_mut(),
                core: ptr::null_mut(),
                registry: ptr::null_mut(),
                state: CallbackState::new(ConnectionState::new(waker, Failure::default())),
            };
            if (api.pw_thread_loop_start)(thread_loop) < 0 {
                return Err("could not start a PipeWire thread loop".into());
            }
            let _lock = connection.lock();
            let pw_loop = (api.pw_thread_loop_get_loop)(thread_loop);
            connection.context = (api.pw_context_new)(pw_loop, ptr::null_mut(), 0);
            silence_log(api);
            if connection.context.is_null() {
                return Err("could not create a PipeWire context".into());
            }
            connection.core = (api.pw_context_connect)(connection.context, ptr::null_mut(), 0);
            if connection.core.is_null() {
                return Err("could not connect to the PipeWire server".into());
            }
            let data = connection.state.as_data();
            let hook = connection.state.core_hook.get();
            core_add_listener(connection.core, hook, &CORE_EVENTS, data);
            connection.registry = core_get_registry(connection.core);
            if connection.registry.is_null() {
                return Err("could not open the PipeWire registry".into());
            }
            let hook = connection.state.registry_hook.get();
            registry_add_listener(connection.registry, hook, &REGISTRY_EVENTS, data);
            Ok(connection)
        }
    }

    fn lock(&self) -> LoopLock {
        // SAFETY: the loop lives as long as the connection.
        unsafe { (self.api.pw_thread_loop_lock)(self.thread_loop) };
        LoopLock {
            api: self.api,
            thread_loop: self.thread_loop,
        }
    }

    /// Wait until `ready` has a value. A recorded failure comes first.
    ///
    /// # Safety
    /// The caller must hold the loop lock exactly once. The wait releases it,
    /// so callbacks run.
    unsafe fn wait_for<T>(
        &self,
        deadline: Instant,
        mut ready: impl FnMut() -> Option<T>,
    ) -> Result<T, String> {
        loop {
            if let Some(error) = self.state.failure.get() {
                return Err(error.to_owned());
            }
            if let Some(value) = ready() {
                return Ok(value);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err("PipeWire did not answer in time".into());
            }
            let mut until = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            unsafe {
                let left = left.as_nanos() as i64;
                (self.api.pw_thread_loop_get_time)(self.thread_loop, &mut until, left);
                (self.api.pw_thread_loop_timed_wait_full)(self.thread_loop, &until);
            }
        }
    }

    /// Wait until the server has handled every earlier request.
    ///
    /// # Safety
    /// As for [`Self::wait_for`].
    unsafe fn round_trip(&self, deadline: Instant) -> Result<(), String> {
        unsafe {
            let seq = core_sync(self.core, PW_ID_CORE, 0);
            if seq < 0 {
                return Err(format!("PipeWire sync failed (error {seq})"));
            }
            self.state.begin_round_trip(seq);
            self.wait_for(deadline, || self.state.round_trip_done().then_some(()))
        }
    }

    /// Stop following the registry and free its snapshot.
    ///
    /// # Safety
    /// The caller must hold the loop lock.
    unsafe fn close_registry(&mut self) {
        let registry = std::mem::replace(&mut self.registry, ptr::null_mut());
        if !registry.is_null() {
            unsafe {
                spa_hook_remove(self.state.registry_hook.get());
                (self.api.pw_proxy_destroy)(registry.cast::<PwProxy>());
            }
        }
        self.state.registry.take();
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: the objects are destroyed in dependency order under the
        // lock. The loop stops without it, as PipeWire requires, and no
        // callback runs after that, so `state` can be freed.
        unsafe {
            let lock = self.lock();
            self.close_registry();
            if !self.core.is_null() {
                spa_hook_remove(self.state.core_hook.get());
                (self.api.pw_core_disconnect)(self.core);
            }
            if !self.context.is_null() {
                (self.api.pw_context_destroy)(self.context);
            }
            drop(lock);
            (self.api.pw_thread_loop_stop)(self.thread_loop);
            (self.api.pw_thread_loop_destroy)(self.thread_loop);
        }
    }
}

/// List the registry. `None` means that PipeWire is absent or did not send
/// the complete list, because part of it would move the port indices.
pub(crate) fn discover() -> Option<Registry> {
    let connection = Connection::open(c"rustel-pw-scan").ok()?;
    let _lock = connection.lock();
    // SAFETY: the lock is held once.
    unsafe { connection.round_trip(Instant::now() + SETUP_LIMIT) }.ok()?;
    Some(connection.state.registry.take())
}

type InputCallback = Box<dyn FnMut(u64, Instant, MidiEvent, &[u8]) + Send>;

struct InputState {
    ignore: midir::Ignore,
    pass_raw: bool,
    opened: Instant,
    /// When the last message arrived. A longer cycle must not move the next
    /// one before it.
    last: Instant,
    bytes: Vec<u8>,
    /// `None` after the callback panicked.
    callback: Option<InputCallback>,
}

impl InputState {
    /// Pass the messages in `bytes` to the callback. A panic must not unwind
    /// into C, so it ends the input instead.
    fn deliver(&mut self, cycle: Option<&Cycle>, failure: &Failure) {
        let Some(callback) = self.callback.as_mut() else {
            return;
        };
        let clock = ClockPair::now();
        let delivered = catch_unwind(AssertUnwindSafe(|| {
            for_each_midi_control(&self.bytes, |frame, bytes| {
                if should_ignore_midi(bytes, self.ignore) {
                    return;
                }
                if let Some(event) = dispatch(bytes, self.pass_raw) {
                    let at = cycle.map_or(clock.instant, |cycle| {
                        clock.past_instant(cycle.input_nanos(frame))
                    });
                    self.last = self.last.max(at);
                    let micros = self.last.saturating_duration_since(self.opened).as_micros();
                    callback(micros as u64, self.last, event, bytes);
                }
            });
        }));
        if delivered.is_err() {
            self.callback = None;
            failure.record("the MIDI input callback panicked");
        }
    }
}

/// What `process()` works on. Nothing else uses it while the filter's hook
/// is in place.
enum ProcessState {
    Output {
        queue: Arc<OutputQueue>,
        sequence: Box<[u8]>,
        message: Box<[u8]>,
    },
    Input(InputState),
}

/// State of one filter and its link. Only the holder of the loop lock may use
/// it, except `failure`, and `port` and `process`, which `process()` uses.
struct LiveState {
    api: &'static PwApi,
    waker: Waker,
    failure: Failure,
    filter_hook: UnsafeCell<SpaHook>,
    link_proxy_hook: UnsafeCell<SpaHook>,
    link_hook: UnsafeCell<SpaHook>,
    link_state: Cell<c_int>,
    port: AtomicPtr<c_void>,
    process: UnsafeCell<ProcessState>,
}

// SAFETY, for every callback below: `data` is the `as_data` pointer of a live
// `CallbackState<LiveState>`. PipeWire holds the loop lock, except for
// `filter_process` on its RT thread.

unsafe extern "C" fn filter_state_changed(
    data: *mut c_void,
    _old: c_int,
    new: c_int,
    error: *const c_char,
) {
    let state = unsafe { &*data.cast::<LiveState>() };
    if new == PW_FILTER_STATE_ERROR {
        unsafe { state.failure.record_error(new, error) };
    } else if new == PW_FILTER_STATE_UNCONNECTED {
        state.failure.record("PipeWire removed the MIDI port");
    }
    unsafe { state.waker.wake() };
}

unsafe extern "C" fn link_info(data: *mut c_void, info: *const PwLinkInfo) {
    let state = unsafe { &*data.cast::<LiveState>() };
    let (new, error) = unsafe { ((*info).state, (*info).error) };
    // A working link returns to lower states while it is set up again. Only
    // the negative ones, error and unlinked, are final.
    if new < PW_LINK_STATE_INIT {
        unsafe { state.failure.record_error(new, error) };
    }
    state.link_state.set(new);
    unsafe { state.waker.wake() };
}

unsafe extern "C" fn link_removed(data: *mut c_void) {
    let state = unsafe { &*data.cast::<LiveState>() };
    state.failure.record("the PipeWire MIDI link was removed");
    unsafe { state.waker.wake() };
}

unsafe extern "C" fn link_error(
    data: *mut c_void,
    _seq: c_int,
    res: c_int,
    message: *const c_char,
) {
    let state = unsafe { &*data.cast::<LiveState>() };
    unsafe {
        state.failure.record_error(res, message);
        state.waker.wake();
    }
}

unsafe extern "C" fn filter_process(data: *mut c_void, position: *mut SpaIoPosition) {
    let state = unsafe { &*data.cast::<LiveState>() };
    let port = state.port.load(Ordering::Acquire);
    if port.is_null() {
        return;
    }
    // SAFETY: the buffer is ours between the dequeue and the queue, and
    // `process()` never runs twice at once, so it alone uses `process`.
    unsafe {
        let buffer = (state.api.pw_filter_dequeue_buffer)(port);
        if buffer.is_null() {
            return;
        }
        if let Some(memory) = MappedBuffer::of(buffer) {
            let cycle = read_cycle(position);
            match &mut *state.process.get() {
                ProcessState::Output {
                    queue,
                    sequence,
                    message,
                } => {
                    let room = memory.size.min(sequence.len());
                    let len =
                        MidiSequenceWriter::new(&mut sequence[..room]).map_or(0, |mut writer| {
                            let now = ClockPair::now().nanos;
                            queue.drain_into(cycle.as_ref(), now, &mut writer, message);
                            writer.finish()
                        });
                    memory.write(&sequence[..len]);
                }
                ProcessState::Input(input) => {
                    memory.read_into(&mut input.bytes);
                    input.deliver(cycle.as_ref(), &state.failure);
                }
            }
        }
        (state.api.pw_filter_queue_buffer)(port, buffer);
    }
}

/// The timing of this cycle, or `None` when the graph has no clock.
///
/// # Safety
/// `position` must be null or come from PipeWire. The driver can write to
/// this shared memory, so each field is read once and no reference is made.
unsafe fn read_cycle(position: *const SpaIoPosition) -> Option<Cycle> {
    if position.is_null() {
        return None;
    }
    unsafe {
        let clock = &raw const (*position).clock;
        Cycle::new(
            (&raw const (*clock).nsec).read_volatile(),
            (&raw const (*clock).duration).read_volatile(),
            (&raw const (*clock).rate.num).read_volatile(),
            (&raw const (*clock).rate.denom).read_volatile(),
        )
    }
}

/// The memory of a dequeued buffer. Other processes map it too, so it is
/// copied through raw pointers and never borrowed as a slice.
struct MappedBuffer {
    data: *mut u8,
    size: usize,
    chunk: *mut SpaChunk,
}

impl MappedBuffer {
    /// # Safety
    /// `buffer` must be a dequeued buffer. The result is valid until the
    /// buffer is queued again.
    unsafe fn of(buffer: *const PwBuffer) -> Option<Self> {
        unsafe {
            let buffer = (*buffer).buffer;
            if buffer.is_null() || (*buffer).n_datas == 0 || (*buffer).datas.is_null() {
                return None;
            }
            let data = (*buffer).datas;
            let memory = Self {
                data: (*data).data.cast(),
                size: (*data).maxsize as usize,
                chunk: (*data).chunk,
            };
            let usable = !memory.data.is_null() && !memory.chunk.is_null() && memory.size > 0;
            usable.then_some(memory)
        }
    }

    /// # Safety
    /// `bytes` must fit in the buffer, and the buffer must still be dequeued.
    unsafe fn write(&self, bytes: &[u8]) {
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), self.data, bytes.len());
            self.chunk.write(SpaChunk {
                offset: 0,
                size: bytes.len() as u32,
                stride: 1,
                flags: 0,
            });
        }
    }

    /// # Safety
    /// The buffer must still be dequeued.
    unsafe fn read_into(&self, bytes: &mut Vec<u8>) {
        bytes.clear();
        unsafe {
            let offset = (&raw const (*self.chunk).offset).read_volatile() as usize % self.size;
            let size = (&raw const (*self.chunk).size).read_volatile() as usize;
            let size = size.min(self.size - offset);
            bytes.reserve(size);
            ptr::copy_nonoverlapping(self.data.add(offset), bytes.as_mut_ptr(), size);
            bytes.set_len(size);
        }
    }
}

/// Whether `midir` would drop this message under the same flags.
fn should_ignore_midi(bytes: &[u8], ignore: midir::Ignore) -> bool {
    match bytes.first() {
        None => true,
        Some(0xF0) => ignore.contains(midir::Ignore::Sysex),
        Some(0xF1 | 0xF8 | 0xF9) => ignore.contains(midir::Ignore::Time),
        Some(0xFE) => ignore.contains(midir::Ignore::ActiveSense),
        Some(_) => false,
    }
}

static FILTER_EVENTS: PwFilterEvents = PwFilterEvents {
    version: PW_VERSION_FILTER_EVENTS,
    destroy: None,
    state_changed: Some(filter_state_changed),
    io_changed: None,
    param_changed: None,
    add_buffer: None,
    remove_buffer: None,
    process: Some(filter_process),
    drained: None,
    command: None,
};

static LINK_PROXY_EVENTS: PwProxyEvents = PwProxyEvents {
    version: PW_VERSION_PROXY_EVENTS,
    destroy: None,
    bound: None,
    removed: Some(link_removed),
    done: None,
    error: Some(link_error),
    bound_props: None,
};

static LINK_EVENTS: PwLinkEvents = PwLinkEvents {
    version: PW_VERSION_LINK_EVENTS,
    info: Some(link_info),
};

/// One MIDI port of ours, and its link to a target port if it has one.
///
/// `connection` comes before `state`: its drop stops the loop, and only then
/// can the state that the loop's callbacks use be freed.
struct LiveSession {
    filter: *mut PwFilter,
    link: *mut PwProxy,
    connection: Connection,
    state: CallbackState<LiveState>,
}

// SAFETY: every PipeWire call holds the loop lock, so any thread can make
// it. The input callback is `Send`.
unsafe impl Send for LiveSession {}

impl LiveSession {
    fn open(
        direction: PortDirection,
        target: Option<&PipeWirePort>,
        label: &str,
        process: ProcessState,
    ) -> Result<Self, String> {
        let connection = Connection::open(c"rustel-pw-midi")?;
        let state = CallbackState::new(LiveState {
            api: connection.api,
            waker: Waker {
                signal: connection.api.pw_thread_loop_signal,
                thread_loop: connection.thread_loop,
            },
            failure: connection.state.failure.clone(),
            filter_hook: UnsafeCell::new(SpaHook::zeroed()),
            link_proxy_hook: UnsafeCell::new(SpaHook::zeroed()),
            link_hook: UnsafeCell::new(SpaHook::zeroed()),
            link_state: Cell::new(PW_LINK_STATE_INIT),
            port: AtomicPtr::new(ptr::null_mut()),
            process: UnsafeCell::new(process),
        });
        let mut session = Self {
            filter: ptr::null_mut(),
            link: ptr::null_mut(),
            connection,
            state,
        };
        let _lock = session.connection.lock();
        let deadline = Instant::now() + SETUP_LIMIT;
        // SAFETY: the lock is held once, and drops before the session.
        unsafe {
            let (node, port) = session.publish(direction, label, deadline)?;
            if let Some(target) = target {
                session.link(direction, (node, port), target, deadline)?;
            }
            session.connection.close_registry();
        }
        session.connection.state.ready.set(true);
        Ok(session)
    }

    /// Create the filter and its port, and return their global ids.
    ///
    /// # Safety
    /// The caller must hold the loop lock exactly once.
    unsafe fn publish(
        &mut self,
        direction: PortDirection,
        label: &str,
        deadline: Instant,
    ) -> Result<(u32, u32), String> {
        let api = self.connection.api;
        // Output must not wait for the loop thread. An input callback can
        // take locks, so it must stay off the RT thread.
        let (category, pw_direction, flags) = match direction {
            PortDirection::Output => ("Playback", PW_DIRECTION_OUTPUT, PW_FILTER_FLAG_RT_PROCESS),
            PortDirection::Input => ("Capture", PW_DIRECTION_INPUT, PW_FILTER_FLAG_NONE),
        };
        unsafe {
            let props = make_properties(
                api,
                &[
                    ("media.type", "Midi"),
                    ("media.category", category),
                    ("media.role", "Music"),
                    ("application.name", "rustel"),
                    ("node.name", registry::NODE_NAME),
                    ("node.description", label),
                    ("node.always-process", "true"),
                ],
            );
            let name = to_cstring(label);
            self.filter = (api.pw_filter_new)(self.connection.core, name.as_ptr(), props);
            if self.filter.is_null() {
                return Err("could not create a PipeWire filter".into());
            }
            let data = self.state.as_data();
            let hook = self.state.filter_hook.get();
            (api.pw_filter_add_listener)(self.filter, hook, &FILTER_EVENTS, data);

            let alias = format!("{}:{label}", registry::NODE_NAME);
            let props = make_properties(
                api,
                &[
                    ("format.dsp", "8 bit raw midi"),
                    ("port.name", label),
                    ("port.alias", &alias),
                ],
            );
            let port = (api.pw_filter_add_port)(
                self.filter,
                pw_direction,
                PW_FILTER_PORT_FLAG_MAP_BUFFERS,
                size_of::<usize>(),
                props,
                ptr::null(),
                0,
            );
            if port.is_null() {
                return Err("could not create a PipeWire port".into());
            }
            self.state.port.store(port, Ordering::Release);
            let result = (api.pw_filter_connect)(self.filter, flags, ptr::null(), 0);
            if result < 0 {
                return Err(format!(
                    "could not start a PipeWire filter (error {result})"
                ));
            }

            let filter = self.filter;
            let connection = &self.connection;
            connection.round_trip(deadline)?;
            let node = connection.wait_for(deadline, || {
                let id = (api.pw_filter_get_node_id)(filter);
                (id != PW_ID_ANY).then_some(id)
            })?;
            let port = connection.wait_for(deadline, || {
                connection.state.registry.borrow().port_of_node(node)
            })?;
            Ok((node, port))
        }
    }

    /// Link our `(node, port)` to `target` and wait until the link can carry
    /// messages.
    ///
    /// # Safety
    /// The caller must hold the loop lock exactly once.
    unsafe fn link(
        &mut self,
        direction: PortDirection,
        ours: (u32, u32),
        target: &PipeWirePort,
        deadline: Instant,
    ) -> Result<(), String> {
        // The server reuses ids, so the whole port must still match.
        let live = self
            .connection
            .state
            .registry
            .borrow()
            .visible(direction, true);
        if !live.contains(target) {
            return Err("the port is no longer available".into());
        }
        let theirs = (target.node_id, target.port_id);
        let (output, input) = match direction {
            PortDirection::Output => (ours, theirs),
            PortDirection::Input => (theirs, ours),
        };
        let ids = [output.0, output.1, input.0, input.1].map(|id| to_cstring(&id.to_string()));
        let keys = [
            c"link.output.node",
            c"link.output.port",
            c"link.input.node",
            c"link.input.port",
        ];
        let items: Vec<SpaDictItem> = keys
            .iter()
            .zip(&ids)
            .map(|(key, id)| SpaDictItem {
                key: key.as_ptr(),
                value: id.as_ptr(),
            })
            .collect();
        let props = SpaDict {
            flags: 0,
            n_items: items.len() as u32,
            items: items.as_ptr(),
        };
        let api = self.connection.api;
        unsafe {
            self.link = core_create_object(
                self.connection.core,
                PW_FACTORY_LINK_CSTR,
                PW_TYPE_INTERFACE_LINK_CSTR,
                PW_VERSION_LINK,
                &props,
            );
            if self.link.is_null() {
                return Err("could not create a PipeWire link".into());
            }
            let data = self.state.as_data();
            let hook = self.state.link_proxy_hook.get();
            (api.pw_proxy_add_listener)(self.link, hook, &LINK_PROXY_EVENTS, data);
            let hook = self.state.link_hook.get();
            let events = (&raw const LINK_EVENTS).cast::<c_void>();
            (api.pw_proxy_add_object_listener)(self.link, hook, events, data);
            self.connection.wait_for(deadline, || {
                (self.state.link_state.get() >= PW_LINK_STATE_PAUSED).then_some(())
            })
        }
    }
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        let api = self.connection.api;
        let _lock = self.connection.lock();
        // SAFETY: the lock is held. Removing the filter's hook waits for a
        // running `process()` and stops the next ones. No hook is left, so
        // the destroy calls cannot call back.
        unsafe {
            spa_hook_remove(self.state.filter_hook.get());
            if !self.link.is_null() {
                spa_hook_remove(self.state.link_hook.get());
                spa_hook_remove(self.state.link_proxy_hook.get());
                (api.pw_proxy_destroy)(self.link);
            }
            if !self.filter.is_null() {
                (api.pw_filter_destroy)(self.filter);
            }
        }
    }
}

/// An open MIDI output.
pub(crate) struct PipeWireOutput {
    queue: Arc<OutputQueue>,
    failure: Failure,
    _session: LiveSession,
}

impl PipeWireOutput {
    /// Open an output linked to `target`, or a port for other software to
    /// connect to when there is no target.
    pub(crate) fn open(target: Option<&PipeWirePort>, label: &str) -> Result<Self, String> {
        let queue = Arc::new(OutputQueue::new());
        let process = ProcessState::Output {
            queue: Arc::clone(&queue),
            sequence: vec![0; SEQUENCE_BYTES].into(),
            message: vec![0; MAX_FRAME_BYTES].into(),
        };
        let session = LiveSession::open(PortDirection::Output, target, label, process)?;
        Ok(Self {
            queue,
            failure: session.state.failure.clone(),
            _session: session,
        })
    }

    pub(crate) fn failure(&self) -> Failure {
        self.failure.clone()
    }
}

impl Drop for PipeWireOutput {
    fn drop(&mut self) {
        // The last messages are the silence. The session closes after this.
        let deadline = Instant::now() + FLUSH_LIMIT;
        while !self.queue.is_delivered()
            && self.failure.get().is_none()
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

impl MidiPort for PipeWireOutput {
    fn send(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.send_scheduled(Instant::now(), bytes)
    }

    fn send_scheduled(&mut self, due: Instant, bytes: &[u8]) -> Result<(), String> {
        if let Some(error) = self.failure.get() {
            return Err(error.to_owned());
        }
        let due_nanos = ClockPair::now().nanos_at(due);
        self.queue
            .push(due_nanos, bytes)
            .map_err(|error| match error {
                PushError::TooLarge => {
                    format!("a MIDI message of {} bytes is too large", bytes.len())
                }
                PushError::Full => "the PipeWire MIDI queue is full".into(),
            })
    }

    fn cancel_queued(&mut self) {
        self.queue.cancel_queued();
    }

    fn take_dropped_late(&mut self) -> u64 {
        self.queue.take_dropped_late()
    }
}

/// An open MIDI input. Dropping it closes the port.
pub(crate) struct PipeWireInput {
    _session: LiveSession,
}

impl PipeWireInput {
    pub(crate) fn open(
        target: &PipeWirePort,
        label: &str,
        ignore: midir::Ignore,
        pass_raw: bool,
        on_message: impl FnMut(u64, Instant, MidiEvent, &[u8]) + Send + 'static,
    ) -> Result<Self, String> {
        let opened = Instant::now();
        let process = ProcessState::Input(InputState {
            ignore,
            pass_raw,
            opened,
            last: opened,
            bytes: Vec::new(),
            callback: Some(Box::new(on_message)),
        });
        let session = LiveSession::open(PortDirection::Input, Some(target), label, process)?;
        Ok(Self { _session: session })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignore_flags_drop_what_midir_drops() {
        for (bytes, ignore, ignored) in [
            (&[0x90, 60, 100][..], midir::Ignore::All, false),
            (&[0xFA], midir::Ignore::All, false),
            (&[0xF8], midir::Ignore::Time, true),
            (&[0xF8], midir::Ignore::None, false),
            (&[0xFE], midir::Ignore::ActiveSense, true),
            (&[0xF0, 0x7E, 0xF7], midir::Ignore::Sysex, true),
        ] {
            assert_eq!(
                should_ignore_midi(bytes, ignore),
                ignored,
                "{bytes:x?} with {ignore:?}"
            );
        }
    }

    #[test]
    fn a_panicking_input_callback_is_called_once_and_recorded() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = Arc::clone(&calls);
        let mut storage = [0; 64];
        let mut writer = MidiSequenceWriter::new(&mut storage).expect("header fits");
        assert!(writer.push_midi(0, &[0x90, 60, 100]));
        let len = writer.finish();
        let now = Instant::now();
        let mut input = InputState {
            ignore: midir::Ignore::None,
            pass_raw: false,
            opened: now,
            last: now,
            bytes: storage[..len].to_vec(),
            callback: Some(Box::new(move |_, _, _, _| {
                seen.fetch_add(1, Ordering::Relaxed);
                panic!("expected by this test");
            })),
        };
        let failure = Failure::default();
        input.deliver(None, &failure);
        input.deliver(None, &failure);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(failure.get().is_some());
    }
}
