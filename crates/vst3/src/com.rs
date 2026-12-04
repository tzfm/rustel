//! The objects the host gives a plugin.
//!
//! A plugin calls these through the VST3 interfaces. The parameter queue
//! and the event list have a fixed size, because the plugin reads them in
//! the audio callback or on a plugin worker of the engine.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{Class, ComWrapper, Interface};

use crate::instance::CopyState;

/// The parameter values one audio block carries to a plugin.
pub(crate) const MAX_CHANGES: usize = 32;

/// Text from a C string field of fixed size.
pub(crate) fn chars_to_string(chars: &[c_char]) -> String {
    let bytes: Vec<u8> = chars
        .iter()
        .take_while(|char| **char != 0)
        .map(|char| *char as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Text from a UTF-16 field of fixed size.
pub(crate) fn wide_to_string(wide: &[u16]) -> String {
    let end = wide
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(wide.len());
    String::from_utf16_lossy(&wide[..end])
}

fn write_wide(text: &str, out: &mut [u16]) {
    let Some(room) = out.len().checked_sub(1) else {
        return;
    };
    let mut len = 0;
    for (unit, slot) in text.encode_utf16().zip(&mut out[..room]) {
        *slot = unit;
        len += 1;
    }
    out[len] = 0;
}

/// A borrowed interface pointer of a host object, for a plugin call.
pub(crate) fn pointer<C: Class, I: Interface>(object: &ComWrapper<C>) -> *mut I {
    object
        .as_com_ref::<I>()
        .map_or(std::ptr::null_mut(), |interface| interface.as_ptr())
}

/// The host a plugin sees. The plugin asks for message objects here.
pub(crate) struct HostApp;

impl Class for HostApp {
    type Interfaces = (IHostApplication,);
}

impl IHostApplicationTrait for HostApp {
    unsafe fn getName(&self, name: *mut String128) -> tresult {
        if name.is_null() {
            return kInvalidArgument;
        }
        write_wide("rustel", unsafe { &mut *name });
        kResultOk
    }

    unsafe fn createInstance(
        &self,
        cid: *mut TUID,
        iid: *mut TUID,
        obj: *mut *mut c_void,
    ) -> tresult {
        if !obj.is_null() {
            unsafe { *obj = std::ptr::null_mut() };
        }
        if cid.is_null() || iid.is_null() || obj.is_null() {
            return kInvalidArgument;
        }
        let wanted_cid: [u8; 16] = unsafe { *cid }.map(|byte| byte as u8);
        let wanted_iid: [u8; 16] = unsafe { *iid }.map(|byte| byte as u8);
        let made = if wanted_cid == IMessage::IID {
            if wanted_iid == IMessage::IID || wanted_iid == FUnknown::IID {
                ComWrapper::new(Message::default())
                    .to_com_ptr::<IMessage>()
                    .map(|message| message.into_raw().cast())
            } else {
                None
            }
        } else if wanted_cid == IAttributeList::IID {
            if wanted_iid == IAttributeList::IID || wanted_iid == FUnknown::IID {
                ComWrapper::new(Attributes::default())
                    .to_com_ptr::<IAttributeList>()
                    .map(|list| list.into_raw().cast())
            } else {
                None
            }
        } else {
            None
        };
        match made {
            Some(object) => {
                unsafe { *obj = object };
                kResultOk
            }
            None => kNoInterface,
        }
    }
}

/// The controller reports edits and restart requests here. There is no
/// plugin window, so the host has nothing to do with an edit. A restart
/// request for a new latency sets the flag in the cell of the copy.
pub(crate) struct Handler {
    state: Arc<CopyState>,
}

impl Handler {
    pub(crate) fn new(state: Arc<CopyState>) -> ComWrapper<Self> {
        ComWrapper::new(Self { state })
    }
}

impl Class for Handler {
    type Interfaces = (IComponentHandler,);
}

impl IComponentHandlerTrait for Handler {
    unsafe fn beginEdit(&self, _id: ParamID) -> tresult {
        kResultOk
    }

    unsafe fn performEdit(&self, _id: ParamID, _value: ParamValue) -> tresult {
        kResultOk
    }

    unsafe fn endEdit(&self, _id: ParamID) -> tresult {
        kResultOk
    }

    unsafe fn restartComponent(&self, flags: int32) -> tresult {
        // A plugin calls this from any thread, also from a plugin worker
        // inside a block. The call takes no lock and makes no allocation.
        // With the release store, the thread that reads the flag sees each
        // write the plugin made before the call. The flag of the host comes
        // after the bit: see `Host::restarts`.
        if flags & RestartFlags_::kLatencyChanged != 0 {
            self.state.latency_changed.store(true, Ordering::Release);
            self.state.restart_asked.store(true, Ordering::Release);
        }
        kResultOk
    }
}

/// Maximum size of a single plugin state buffer in memory (64 MiB).
const MAX_STREAM_BYTES: usize = 64 * 1024 * 1024;

/// A plugin state in memory.
pub(crate) struct Stream {
    state: Mutex<(Vec<u8>, usize)>,
}

impl Stream {
    pub(crate) fn new(bytes: Vec<u8>) -> ComWrapper<Self> {
        ComWrapper::new(Self {
            state: Mutex::new((bytes, 0)),
        })
    }

    /// Moves the read position back to the first byte.
    pub(crate) fn rewind(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).1 = 0;
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .is_empty()
    }
}

impl Class for Stream {
    type Interfaces = (IBStream,);
}

impl IBStreamTrait for Stream {
    unsafe fn read(&self, buffer: *mut c_void, count: int32, done: *mut int32) -> tresult {
        if !done.is_null() {
            unsafe { *done = 0 };
        }
        let Ok(wanted) = usize::try_from(count) else {
            return kInvalidArgument;
        };
        if wanted > 0 && buffer.is_null() {
            return kInvalidArgument;
        }
        let Ok(mut state) = self.state.lock() else {
            return kInternalError;
        };
        let (bytes, at) = &mut *state;
        let len = wanted.min(bytes.len().saturating_sub(*at));
        if len > 0 {
            unsafe { std::ptr::copy_nonoverlapping(bytes[*at..].as_ptr(), buffer.cast(), len) };
            *at += len;
        }
        if !done.is_null() {
            unsafe { *done = len as int32 };
        }
        kResultOk
    }

    unsafe fn write(&self, buffer: *mut c_void, count: int32, done: *mut int32) -> tresult {
        if !done.is_null() {
            unsafe { *done = 0 };
        }
        let Ok(len) = usize::try_from(count) else {
            return kInvalidArgument;
        };
        if len > 0 && buffer.is_null() {
            return kInvalidArgument;
        }
        let Ok(mut state) = self.state.lock() else {
            return kInternalError;
        };
        let (bytes, at) = &mut *state;
        if len > 0 {
            let Some(end) = at.checked_add(len) else {
                return kOutOfMemory;
            };
            if end > MAX_STREAM_BYTES {
                return kOutOfMemory;
            }
            if bytes.len() < end {
                if bytes.try_reserve(end - bytes.len()).is_err() {
                    return kOutOfMemory;
                }
                bytes.resize(end, 0);
            }
            let source = unsafe { std::slice::from_raw_parts(buffer.cast::<u8>(), len) };
            bytes[*at..end].copy_from_slice(source);
            *at = end;
        }
        if !done.is_null() {
            unsafe { *done = len as int32 };
        }
        kResultOk
    }

    unsafe fn seek(&self, pos: int64, mode: int32, result: *mut int64) -> tresult {
        let Ok(mut state) = self.state.lock() else {
            return kInternalError;
        };
        let (bytes, at) = &mut *state;
        let base = match mode as IBStream_::IStreamSeekMode {
            IBStream_::IStreamSeekMode_::kIBSeekSet => 0,
            IBStream_::IStreamSeekMode_::kIBSeekCur => *at as i64,
            IBStream_::IStreamSeekMode_::kIBSeekEnd => bytes.len() as i64,
            _ => return kInvalidArgument,
        };
        *at = base.saturating_add(pos).clamp(0, bytes.len() as i64) as usize;
        if !result.is_null() {
            unsafe { *result = *at as int64 };
        }
        kResultOk
    }

    unsafe fn tell(&self, pos: *mut int64) -> tresult {
        if pos.is_null() {
            return kInvalidArgument;
        }
        let Ok(state) = self.state.lock() else {
            return kInternalError;
        };
        unsafe { *pos = state.1 as int64 };
        kResultOk
    }
}

enum Value {
    Int(i64),
    Float(f64),
    Text(Vec<u16>),
    Binary(Vec<u8>),
}

/// The values of a message between the two halves of a plugin.
#[derive(Default)]
pub(crate) struct Attributes {
    values: Mutex<HashMap<Vec<u8>, Value>>,
}

impl Attributes {
    fn set(&self, id: *const c_char, value: Value) -> tresult {
        if id.is_null() {
            return kInvalidArgument;
        }
        let key = unsafe { CStr::from_ptr(id) }.to_bytes().to_vec();
        let Ok(mut values) = self.values.lock() else {
            return kInternalError;
        };
        values.insert(key, value);
        kResultOk
    }

    fn get(&self, id: *const c_char, read: impl FnOnce(&Value) -> bool) -> tresult {
        if id.is_null() {
            return kInvalidArgument;
        }
        let key = unsafe { CStr::from_ptr(id) }.to_bytes();
        let Ok(values) = self.values.lock() else {
            return kInternalError;
        };
        match values.get(key) {
            Some(value) if read(value) => kResultOk,
            _ => kResultFalse,
        }
    }
}

impl Class for Attributes {
    type Interfaces = (IAttributeList,);
}

impl IAttributeListTrait for Attributes {
    unsafe fn setInt(&self, id: IAttributeList_::AttrID, value: int64) -> tresult {
        self.set(id, Value::Int(value))
    }

    unsafe fn getInt(&self, id: IAttributeList_::AttrID, value: *mut int64) -> tresult {
        self.get(id, |stored| match stored {
            Value::Int(stored) if !value.is_null() => {
                unsafe { *value = *stored };
                true
            }
            _ => false,
        })
    }

    unsafe fn setFloat(&self, id: IAttributeList_::AttrID, value: f64) -> tresult {
        self.set(id, Value::Float(value))
    }

    unsafe fn getFloat(&self, id: IAttributeList_::AttrID, value: *mut f64) -> tresult {
        self.get(id, |stored| match stored {
            Value::Float(stored) if !value.is_null() => {
                unsafe { *value = *stored };
                true
            }
            _ => false,
        })
    }

    unsafe fn setString(&self, id: IAttributeList_::AttrID, string: *const TChar) -> tresult {
        if string.is_null() {
            return kInvalidArgument;
        }
        let mut text = Vec::new();
        let mut at = 0;
        loop {
            let unit = unsafe { *string.add(at) };
            if unit == 0 {
                break;
            }
            text.push(unit);
            at += 1;
        }
        self.set(id, Value::Text(text))
    }

    unsafe fn getString(
        &self,
        id: IAttributeList_::AttrID,
        string: *mut TChar,
        size_in_bytes: uint32,
    ) -> tresult {
        self.get(id, |stored| match stored {
            Value::Text(stored) if !string.is_null() && size_in_bytes >= 2 => {
                let room = size_in_bytes as usize / 2 - 1;
                let len = stored.len().min(room);
                unsafe {
                    std::ptr::copy_nonoverlapping(stored.as_ptr(), string, len);
                    *string.add(len) = 0;
                }
                true
            }
            _ => false,
        })
    }

    unsafe fn setBinary(
        &self,
        id: IAttributeList_::AttrID,
        data: *const c_void,
        size_in_bytes: uint32,
    ) -> tresult {
        if data.is_null() {
            return kInvalidArgument;
        }
        let bytes =
            unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size_in_bytes as usize) };
        self.set(id, Value::Binary(bytes.to_vec()))
    }

    unsafe fn getBinary(
        &self,
        id: IAttributeList_::AttrID,
        data: *mut *const c_void,
        size_in_bytes: *mut uint32,
    ) -> tresult {
        // The pointer stays good until the plugin sets this value again.
        self.get(id, |stored| match stored {
            Value::Binary(stored) if !data.is_null() && !size_in_bytes.is_null() => {
                unsafe {
                    *data = stored.as_ptr().cast();
                    *size_in_bytes = stored.len() as uint32;
                }
                true
            }
            _ => false,
        })
    }
}

/// A message between the two halves of a plugin.
pub(crate) struct Message {
    id: Mutex<CString>,
    attributes: ComWrapper<Attributes>,
}

impl Default for Message {
    fn default() -> Self {
        Self {
            id: Mutex::new(CString::default()),
            attributes: ComWrapper::new(Attributes::default()),
        }
    }
}

impl Class for Message {
    type Interfaces = (IMessage,);
}

impl IMessageTrait for Message {
    unsafe fn getMessageID(&self) -> FIDString {
        // The pointer stays good until the plugin sets a new id.
        match self.id.lock() {
            Ok(id) => id.as_ptr(),
            Err(_) => c"".as_ptr(),
        }
    }

    unsafe fn setMessageID(&self, id: FIDString) {
        let text = if id.is_null() {
            CString::default()
        } else {
            unsafe { CStr::from_ptr(id) }.to_owned()
        };
        if let Ok(mut slot) = self.id.lock() {
            *slot = text;
        }
    }

    unsafe fn getAttributes(&self) -> *mut IAttributeList {
        pointer(&self.attributes)
    }
}

/// The values of one parameter in one audio block, each with its frame.
pub(crate) struct Queue {
    id: AtomicU32,
    points: std::cell::UnsafeCell<[(i32, f64); MAX_POINTS]>,
    used: AtomicUsize,
}

/// The values one parameter takes in one audio block.
const MAX_POINTS: usize = 8;

// SAFETY: one thread, the thread that runs the block, writes a queue and
// then calls the plugin, and the plugin reads the queue only in that call.
unsafe impl Send for Queue {}
unsafe impl Sync for Queue {}

impl Queue {
    fn new() -> Self {
        Self {
            id: AtomicU32::new(0),
            points: std::cell::UnsafeCell::new([(0, 0.0); MAX_POINTS]),
            used: AtomicUsize::new(0),
        }
    }

    /// Adds a value at a frame, in frame order. A value at the same frame
    /// as an earlier one takes its place. A full queue changes its last
    /// value.
    fn push(&self, offset: i32, value: f64) {
        // SAFETY: only the thread that runs the block writes, and no read
        // runs now.
        let points = unsafe { &mut *self.points.get() };
        let used = self.used.load(Ordering::Relaxed);
        let at = points[..used]
            .iter()
            .position(|point| point.0 > offset)
            .unwrap_or(used);
        if at > 0 && points[at - 1].0 == offset {
            points[at - 1].1 = value;
        } else if used == MAX_POINTS {
            points[MAX_POINTS - 1] = (points[MAX_POINTS - 1].0.max(offset), value);
        } else {
            points.copy_within(at..used, at + 1);
            points[at] = (offset, value);
            self.used.store(used + 1, Ordering::Relaxed);
        }
    }
}

impl Class for Queue {
    type Interfaces = (IParamValueQueue,);
}

impl IParamValueQueueTrait for Queue {
    unsafe fn getParameterId(&self) -> ParamID {
        self.id.load(Ordering::Relaxed)
    }

    unsafe fn getPointCount(&self) -> int32 {
        self.used.load(Ordering::Relaxed) as int32
    }

    unsafe fn getPoint(&self, index: int32, offset: *mut int32, value: *mut ParamValue) -> tresult {
        let used = self.used.load(Ordering::Relaxed);
        match usize::try_from(index) {
            Ok(index) if index < used && !offset.is_null() && !value.is_null() => {
                // SAFETY: the thread that runs the block does not write in a
                // plugin call.
                let point = unsafe { (&*self.points.get())[index] };
                unsafe {
                    *offset = point.0;
                    *value = point.1;
                }
                kResultOk
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn addPoint(&self, offset: int32, value: ParamValue, index: *mut int32) -> tresult {
        self.push(offset, value);
        if !index.is_null() {
            // SAFETY: the thread that runs the block does not write in a
            // plugin call, and the plugin passes its own index.
            let points = unsafe { &*self.points.get() };
            let used = self.used.load(Ordering::Relaxed);
            let at = points[..used]
                .iter()
                .position(|point| point.0 == offset)
                .unwrap_or(used.saturating_sub(1));
            unsafe { *index = at as int32 };
        }
        kResultOk
    }
}

/// The parameter values of one audio block. The queues are made one time,
/// so a new value costs no allocation.
pub(crate) struct Changes {
    queues: Vec<ComWrapper<Queue>>,
    used: AtomicUsize,
}

impl Changes {
    pub(crate) fn new() -> ComWrapper<Self> {
        ComWrapper::new(Self {
            queues: (0..MAX_CHANGES)
                .map(|_| ComWrapper::new(Queue::new()))
                .collect(),
            used: AtomicUsize::new(0),
        })
    }

    /// Adds a value of a parameter at a frame of the next block. Returns
    /// false when the block has no room for one more parameter.
    pub(crate) fn push(&self, id: u32, offset: i32, value: f64) -> bool {
        let Some(slot) = self.slot(id) else {
            return false;
        };
        self.queues[slot].push(offset, value);
        true
    }

    /// The queue of `id`, a new one when the block has none yet. None when
    /// the block has no room for one more parameter.
    fn slot(&self, id: u32) -> Option<usize> {
        let used = self.used.load(Ordering::Relaxed);
        let slot = self.queues[..used]
            .iter()
            .position(|queue| queue.id.load(Ordering::Relaxed) == id)
            .unwrap_or(used);
        let queue = self.queues.get(slot)?;
        if slot == used {
            queue.id.store(id, Ordering::Relaxed);
            queue.used.store(0, Ordering::Relaxed);
            self.used.store(used + 1, Ordering::Relaxed);
        }
        Some(slot)
    }

    pub(crate) fn clear(&self) {
        self.used.store(0, Ordering::Relaxed);
    }
}

impl Class for Changes {
    type Interfaces = (IParameterChanges,);
}

impl IParameterChangesTrait for Changes {
    unsafe fn getParameterCount(&self) -> int32 {
        self.used.load(Ordering::Relaxed) as int32
    }

    unsafe fn getParameterData(&self, index: int32) -> *mut IParamValueQueue {
        let used = self.used.load(Ordering::Relaxed);
        match usize::try_from(index) {
            Ok(index) if index < used => pointer(&self.queues[index]),
            _ => std::ptr::null_mut(),
        }
    }

    /// A plugin writes the values it changes itself in the output list of
    /// a block, which the host reads none of. The list is still given, as
    /// hosts give one: a plugin made with DPF asserts on every block
    /// without it.
    unsafe fn addParameterData(
        &self,
        id: *const ParamID,
        index: *mut int32,
    ) -> *mut IParamValueQueue {
        if id.is_null() {
            return std::ptr::null_mut();
        }
        // SAFETY: the plugin passes its own id and index for this call.
        let Some(slot) = self.slot(unsafe { *id }) else {
            return std::ptr::null_mut();
        };
        if !index.is_null() {
            unsafe { *index = slot as int32 };
        }
        pointer(&self.queues[slot])
    }
}

/// The note starts and note ends one audio block carries to a plugin.
pub(crate) const MAX_EVENTS: usize = 256;

/// The note events of one audio block. The list has a fixed size, so a new
/// event costs no allocation. The thread that runs the block fills the list
/// before the plugin call and the plugin reads the list in that call.
pub(crate) struct Events {
    events: std::cell::UnsafeCell<[Event; MAX_EVENTS]>,
    used: AtomicUsize,
}

// SAFETY: one thread, the thread that runs the block, writes the list and
// then calls the plugin, and the plugin reads the list only in that call.
unsafe impl Send for Events {}
unsafe impl Sync for Events {}

impl Events {
    pub(crate) fn new() -> ComWrapper<Self> {
        ComWrapper::new(Self {
            // SAFETY: an event is numbers only, and all zero is an event.
            events: std::cell::UnsafeCell::new(unsafe { std::mem::zeroed() }),
            used: AtomicUsize::new(0),
        })
    }

    /// Adds an event. Returns false when the block is full.
    pub(crate) fn push(&self, event: Event) -> bool {
        let used = self.used.load(Ordering::Relaxed);
        if used == MAX_EVENTS {
            return false;
        }
        // SAFETY: only the thread that runs the block writes, and no read
        // runs now.
        unsafe { (&mut *self.events.get())[used] = event };
        self.used.store(used + 1, Ordering::Relaxed);
        true
    }

    pub(crate) fn clear(&self) {
        self.used.store(0, Ordering::Relaxed);
    }

    /// Puts the events in the order of their frames. An end goes before a
    /// start at the same frame: the end is of a note that started before,
    /// and a plugin ends a note by its key.
    pub(crate) fn sort(&self) {
        let used = self.used.load(Ordering::Relaxed);
        // SAFETY: only the thread that runs the block writes, and no read
        // runs now.
        let events = unsafe { &mut (&mut *self.events.get())[..used] };
        let place = |event: &Event| {
            let start = event.r#type == Event_::EventTypes_::kNoteOnEvent as u16;
            (event.sampleOffset, start)
        };
        // An insertion sort: most blocks carry a few events, and the sort
        // makes no allocation. `MAX_EVENTS` bounds the work of a full block.
        for at in 1..events.len() {
            let mut slot = at;
            while slot > 0 && place(&events[slot - 1]) > place(&events[slot]) {
                events.swap(slot - 1, slot);
                slot -= 1;
            }
        }
    }
}

impl Class for Events {
    type Interfaces = (IEventList,);
}

impl IEventListTrait for Events {
    unsafe fn getEventCount(&self) -> int32 {
        self.used.load(Ordering::Relaxed) as int32
    }

    unsafe fn getEvent(&self, index: int32, event: *mut Event) -> tresult {
        let used = self.used.load(Ordering::Relaxed);
        match usize::try_from(index) {
            Ok(index) if index < used && !event.is_null() => {
                // SAFETY: the thread that runs the block does not write in a
                // plugin call.
                unsafe { *event = (&*self.events.get())[index] };
                kResultOk
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn addEvent(&self, _event: *mut Event) -> tresult {
        kResultFalse
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A restart request for a new latency sets the flag in the cell of the
    /// copy and the flag of the host, also with other requests in the same
    /// call. Each other request leaves the flags as they are.
    #[test]
    fn a_restart_for_a_new_latency_sets_the_flag_of_the_copy() {
        let state = Arc::new(CopyState::default());
        let handler: vst3::ComPtr<IComponentHandler> = Handler::new(Arc::clone(&state))
            .to_com_ptr()
            .expect("the handler interface");
        // SAFETY: the pointer holds the handler for the whole test, and the
        // call reads no pointer.
        let restart = |flags| unsafe { handler.restartComponent(flags) };
        let changed = || state.latency_changed.load(Ordering::Acquire);
        let asked = || state.restart_asked.load(Ordering::Acquire);
        assert_eq!(restart(!RestartFlags_::kLatencyChanged), kResultOk);
        assert!(!changed() && !asked());
        let flags = RestartFlags_::kParamValuesChanged | RestartFlags_::kLatencyChanged;
        assert_eq!(restart(flags), kResultOk);
        assert!(changed() && asked());
        state.restart_asked.store(false, Ordering::Release);
        assert_eq!(restart(!RestartFlags_::kLatencyChanged), kResultOk);
        assert!(changed() && !asked());
    }

    /// A plugin that writes its own parameter values gets a queue for each
    /// one, reads back what it wrote, and the list is empty again once the
    /// block is cleared.
    #[test]
    fn a_plugin_writes_its_own_values_in_the_output_list() {
        let list = Changes::new();
        let changes: vst3::ComPtr<IParameterChanges> =
            list.to_com_ptr().expect("the parameter changes interface");
        let (first, second): (ParamID, ParamID) = (7, 9);
        let (mut at_first, mut at_second) = (-1, -1);
        // SAFETY: the pointer holds the list for the whole test, and each
        // call is handed live locals.
        unsafe {
            let one = changes.addParameterData(&first, &mut at_first);
            let other = changes.addParameterData(&second, &mut at_second);
            assert!(!one.is_null() && !other.is_null() && one != other);
            assert_eq!((at_first, at_second), (0, 1));
            assert_eq!(changes.getParameterCount(), 2);
            assert_eq!(changes.getParameterData(1), other);
            let queue = vst3::ComRef::from_raw(one).expect("the queue");
            assert_eq!(queue.getParameterId(), 7);
            let mut point = -1;
            assert_eq!(queue.addPoint(32, 0.5, &mut point), kResultOk);
            assert_eq!(point, 0);
            assert_eq!(queue.getPointCount(), 1);
            let (mut offset, mut value) = (0, 0.0);
            assert_eq!(queue.getPoint(0, &mut offset, &mut value), kResultOk);
            assert_eq!((offset, value), (32, 0.5));
        }
        list.clear();
        // SAFETY: as above.
        assert_eq!(unsafe { changes.getParameterCount() }, 0);
    }

    #[test]
    fn host_create_instance_checks_requested_interface_iid() {
        let host: vst3::ComPtr<IHostApplication> = ComWrapper::new(HostApp)
            .to_com_ptr()
            .expect("host application");
        let to_tuid = |iid: [u8; 16]| iid.map(|b| b as c_char);
        let mut msg_cid = to_tuid(IMessage::IID);
        let mut msg_iid = to_tuid(IMessage::IID);
        let mut attr_iid = to_tuid(IAttributeList::IID);
        let mut unk_iid = to_tuid(FUnknown::IID);

        unsafe {
            let mut out = std::ptr::null_mut();
            assert_eq!(
                host.createInstance(&mut msg_cid, std::ptr::null_mut(), &mut out),
                kInvalidArgument
            );
            assert!(out.is_null());

            // Mismatched IID (asking for IAttributeList on IMessage) must not return an IMessage*.
            assert_eq!(
                host.createInstance(&mut msg_cid, &mut attr_iid, &mut out),
                kNoInterface
            );
            assert!(out.is_null());

            // Exact IID and FUnknown both succeed and yield releasable COM pointers.
            assert_eq!(
                host.createInstance(&mut msg_cid, &mut msg_iid, &mut out),
                kResultOk
            );
            let msg: vst3::ComPtr<IMessage> =
                vst3::ComPtr::from_raw(out.cast()).expect("IMessage pointer");
            drop(msg);

            out = std::ptr::null_mut();
            assert_eq!(
                host.createInstance(&mut msg_cid, &mut unk_iid, &mut out),
                kResultOk
            );
            let unk: vst3::ComPtr<FUnknown> =
                vst3::ComPtr::from_raw(out.cast()).expect("FUnknown pointer");
            drop(unk);
        }
    }

    #[test]
    fn stream_rejects_null_buffers_negative_counts_and_oversized_writes() {
        let stream: vst3::ComPtr<IBStream> = Stream::new(vec![1, 2, 3, 4])
            .to_com_ptr()
            .expect("IBStream");
        let mut done = -1;
        unsafe {
            assert_eq!(
                stream.read(std::ptr::null_mut(), 4, &mut done),
                kInvalidArgument
            );
            assert_eq!(done, 0);

            done = -1;
            assert_eq!(
                stream.write(std::ptr::null_mut(), 4, &mut done),
                kInvalidArgument
            );
            assert_eq!(done, 0);

            let mut buf = [0u8; 4];
            done = -1;
            assert_eq!(
                stream.read(buf.as_mut_ptr().cast(), -1, &mut done),
                kInvalidArgument
            );
            assert_eq!(done, 0);

            done = -1;
            assert_eq!(
                stream.write(
                    buf.as_mut_ptr().cast(),
                    (MAX_STREAM_BYTES + 1) as int32,
                    &mut done
                ),
                kOutOfMemory
            );
            assert_eq!(done, 0);

            // Zero-length calls with null buffer remain valid no-ops.
            done = -1;
            assert_eq!(stream.read(std::ptr::null_mut(), 0, &mut done), kResultOk);
            assert_eq!(done, 0);
        }
    }
}
