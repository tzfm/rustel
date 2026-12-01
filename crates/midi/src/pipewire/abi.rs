/*
abi.rs - PipeWire 0.3 / SPA 0.2 runtime ABI bindings via dlopen
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

//! Minimal PipeWire 0.3 / SPA 0.2 C ABI definitions loaded dynamically from
//! `libpipewire-0.3.so.0` at runtime.
//!
//! Loading at runtime avoids adding a compile-time `libpipewire-0.3-dev` or
//! `clang` build dependency on Linux while working automatically whenever a
//! PipeWire daemon is active.

use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::ptr;
use std::sync::OnceLock;

pub(super) const PW_ID_CORE: u32 = 0;
pub(super) const PW_ID_ANY: u32 = u32::MAX;
pub(super) const PW_VERSION_REGISTRY: u32 = 3;
pub(super) const PW_VERSION_LINK: u32 = 3;
pub(super) const PW_VERSION_CORE_EVENTS: u32 = 1;
pub(super) const PW_VERSION_REGISTRY_EVENTS: u32 = 0;
pub(super) const PW_VERSION_PROXY_EVENTS: u32 = 1;
pub(super) const PW_VERSION_FILTER_EVENTS: u32 = 1;

pub(super) const SPA_LOG_LEVEL_NONE: c_uint = 0;

pub(super) const PW_DIRECTION_INPUT: c_uint = 0;
pub(super) const PW_DIRECTION_OUTPUT: c_uint = 1;

pub(super) const PW_VERSION_LINK_EVENTS: u32 = 0;

pub(super) const PW_LINK_STATE_INIT: c_int = 0;
pub(super) const PW_LINK_STATE_PAUSED: c_int = 3;

pub(super) const PW_FILTER_FLAG_NONE: c_uint = 0;
pub(super) const PW_FILTER_FLAG_RT_PROCESS: c_uint = 1 << 2;

pub(super) const PW_FILTER_PORT_FLAG_MAP_BUFFERS: c_uint = 1 << 0;

pub(super) const PW_FILTER_STATE_ERROR: c_int = -1;
pub(super) const PW_FILTER_STATE_UNCONNECTED: c_int = 0;

pub(super) const PW_TYPE_INTERFACE_NODE: &str = "PipeWire:Interface:Node";
pub(super) const PW_TYPE_INTERFACE_PORT: &str = "PipeWire:Interface:Port";
pub(super) const PW_TYPE_INTERFACE_LINK_CSTR: &CStr = c"PipeWire:Interface:Link";
pub(super) const PW_FACTORY_LINK_CSTR: &CStr = c"link-factory";

pub(super) enum PwThreadLoop {}
pub(super) enum PwLoop {}
pub(super) enum PwContext {}
pub(super) enum PwCore {}
pub(super) enum PwRegistry {}
pub(super) enum PwProxy {}
pub(super) enum PwFilter {}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct SpaList {
    pub next: *mut SpaList,
    pub prev: *mut SpaList,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct SpaCallbacks {
    pub funcs: *const c_void,
    pub data: *mut c_void,
}

#[repr(C)]
pub(super) struct SpaInterface {
    pub type_: *const c_char,
    pub version: u32,
    pub cb: SpaCallbacks,
}

#[repr(C)]
pub(super) struct SpaHook {
    pub link: SpaList,
    pub cb: SpaCallbacks,
    pub removed: Option<unsafe extern "C" fn(*mut SpaHook)>,
    pub priv_: *mut c_void,
}

impl SpaHook {
    pub(super) const fn zeroed() -> Self {
        Self {
            link: SpaList {
                next: ptr::null_mut(),
                prev: ptr::null_mut(),
            },
            cb: SpaCallbacks {
                funcs: ptr::null(),
                data: ptr::null_mut(),
            },
            removed: None,
            priv_: ptr::null_mut(),
        }
    }
}

/// Detach `hook` from its list. A hook that was never added is left alone.
///
/// # Safety
/// `hook` must be valid, and the caller must hold the thread loop lock that
/// guards its list. No reference to the hook may be live: `removed` writes to
/// it.
pub(super) unsafe fn spa_hook_remove(hook: *mut SpaHook) {
    unsafe {
        let SpaList { next, prev } = (*hook).link;
        if !prev.is_null() && !next.is_null() {
            (*prev).next = next;
            (*next).prev = prev;
            (*hook).link = SpaList {
                next: ptr::null_mut(),
                prev: ptr::null_mut(),
            };
        }
        if let Some(removed) = (*hook).removed {
            removed(hook);
        }
    }
}

#[repr(C)]
pub(super) struct SpaDictItem {
    pub key: *const c_char,
    pub value: *const c_char,
}

#[repr(C)]
pub(super) struct SpaDict {
    pub flags: u32,
    pub n_items: u32,
    pub items: *const SpaDictItem,
}

#[repr(C)]
pub(super) struct PwProperties {
    pub dict: SpaDict,
    pub flags: u32,
}

#[repr(C)]
pub(super) struct SpaChunk {
    pub offset: u32,
    pub size: u32,
    pub stride: i32,
    pub flags: i32,
}

#[repr(C)]
pub(super) struct SpaData {
    pub type_: u32,
    pub flags: u32,
    pub fd: i64,
    pub mapoffset: u32,
    pub maxsize: u32,
    pub data: *mut c_void,
    pub chunk: *mut SpaChunk,
}

#[repr(C)]
pub(super) struct SpaBuffer {
    pub n_metas: u32,
    pub n_datas: u32,
    pub metas: *mut c_void,
    pub datas: *mut SpaData,
}

#[repr(C)]
pub(super) struct PwBuffer {
    pub buffer: *mut SpaBuffer,
    pub user_data: *mut c_void,
    pub size: u64,
    pub requested: u64,
    pub time: u64,
}

#[repr(C)]
pub(super) struct PwCoreEvents {
    pub version: u32,
    pub info: Option<unsafe extern "C" fn(*mut c_void, *const c_void)>,
    pub done: Option<unsafe extern "C" fn(*mut c_void, u32, c_int)>,
    pub ping: Option<unsafe extern "C" fn(*mut c_void, u32, c_int)>,
    pub error: Option<unsafe extern "C" fn(*mut c_void, u32, c_int, c_int, *const c_char)>,
    pub remove_id: Option<unsafe extern "C" fn(*mut c_void, u32)>,
    pub bound_id: Option<unsafe extern "C" fn(*mut c_void, u32, u32)>,
    pub add_mem: Option<unsafe extern "C" fn(*mut c_void, u32, u32, c_int, u32)>,
    pub remove_mem: Option<unsafe extern "C" fn(*mut c_void, u32)>,
    pub bound_props: Option<unsafe extern "C" fn(*mut c_void, u32, u32, *const SpaDict)>,
}

#[repr(C)]
pub(super) struct PwCoreMethods {
    pub version: u32,
    pub add_listener: Option<
        unsafe extern "C" fn(*mut c_void, *mut SpaHook, *const PwCoreEvents, *mut c_void) -> c_int,
    >,
    pub hello: Option<unsafe extern "C" fn(*mut c_void, u32) -> c_int>,
    pub sync: Option<unsafe extern "C" fn(*mut c_void, u32, c_int) -> c_int>,
    pub pong: Option<unsafe extern "C" fn(*mut c_void, u32, c_int) -> c_int>,
    pub error: Option<unsafe extern "C" fn(*mut c_void, u32, c_int, c_int, *const c_char) -> c_int>,
    pub get_registry: Option<unsafe extern "C" fn(*mut c_void, u32, usize) -> *mut PwRegistry>,
    pub create_object: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
            *const c_char,
            u32,
            *const SpaDict,
            usize,
        ) -> *mut c_void,
    >,
    pub destroy: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>,
}

#[repr(C)]
pub(super) struct PwRegistryEvents {
    pub version: u32,
    pub global:
        Option<unsafe extern "C" fn(*mut c_void, u32, u32, *const c_char, u32, *const SpaDict)>,
    pub global_remove: Option<unsafe extern "C" fn(*mut c_void, u32)>,
}

#[repr(C)]
pub(super) struct PwRegistryMethods {
    pub version: u32,
    pub add_listener: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut SpaHook,
            *const PwRegistryEvents,
            *mut c_void,
        ) -> c_int,
    >,
    pub bind:
        Option<unsafe extern "C" fn(*mut c_void, u32, *const c_char, u32, usize) -> *mut c_void>,
    pub destroy: Option<unsafe extern "C" fn(*mut c_void, u32) -> c_int>,
}

#[repr(C)]
pub(super) struct PwProxyEvents {
    pub version: u32,
    pub destroy: Option<unsafe extern "C" fn(*mut c_void)>,
    pub bound: Option<unsafe extern "C" fn(*mut c_void, u32)>,
    pub removed: Option<unsafe extern "C" fn(*mut c_void)>,
    pub done: Option<unsafe extern "C" fn(*mut c_void, c_int)>,
    pub error: Option<unsafe extern "C" fn(*mut c_void, c_int, c_int, *const c_char)>,
    pub bound_props: Option<unsafe extern "C" fn(*mut c_void, u32, *const SpaDict)>,
}

#[repr(C)]
pub(super) struct PwLinkInfo {
    pub id: u32,
    pub output_node_id: u32,
    pub output_port_id: u32,
    pub input_node_id: u32,
    pub input_port_id: u32,
    pub change_mask: u64,
    pub state: c_int,
    pub error: *const c_char,
    pub format: *const c_void,
    pub props: *const SpaDict,
}

#[repr(C)]
pub(super) struct PwLinkEvents {
    pub version: u32,
    pub info: Option<unsafe extern "C" fn(*mut c_void, *const PwLinkInfo)>,
}

#[repr(C)]
pub(super) struct SpaFraction {
    pub num: u32,
    pub denom: u32,
}

#[repr(C)]
pub(super) struct SpaIoClock {
    pub flags: u32,
    pub id: u32,
    pub name: [c_char; 64],
    /// Start of the cycle in `CLOCK_MONOTONIC` nanoseconds.
    pub nsec: u64,
    /// Seconds per frame.
    pub rate: SpaFraction,
    pub position: u64,
    /// Length of the cycle in frames.
    pub duration: u64,
    pub delay: i64,
    pub rate_diff: f64,
    pub next_nsec: u64,
    pub target_rate: SpaFraction,
    pub target_duration: u64,
    pub target_seq: u32,
    pub cycle: u32,
    pub xrun: u64,
}

#[repr(C)]
pub(super) struct SpaIoVideoSize {
    pub flags: u32,
    pub stride: u32,
    pub size: [u32; 2],
    pub framerate: SpaFraction,
    pub padding: [u32; 4],
}

/// The head of `spa_io_position`. The segment array that follows is never
/// read, so this type must only be used behind a pointer from PipeWire.
#[repr(C)]
pub(super) struct SpaIoPosition {
    pub clock: SpaIoClock,
    pub video: SpaIoVideoSize,
    pub offset: i64,
    pub state: u32,
    pub n_segments: u32,
}

#[repr(C)]
pub(super) struct PwFilterEvents {
    pub version: u32,
    pub destroy: Option<unsafe extern "C" fn(*mut c_void)>,
    pub state_changed: Option<unsafe extern "C" fn(*mut c_void, c_int, c_int, *const c_char)>,
    pub io_changed: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *mut c_void, u32)>,
    pub param_changed: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *const c_void)>,
    pub add_buffer: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *mut PwBuffer)>,
    pub remove_buffer: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *mut PwBuffer)>,
    pub process: Option<unsafe extern "C" fn(*mut c_void, *mut SpaIoPosition)>,
    pub drained: Option<unsafe extern "C" fn(*mut c_void)>,
    pub command: Option<unsafe extern "C" fn(*mut c_void, *const c_void)>,
}

/// Layouts of the 64-bit PipeWire 0.3 and SPA 0.2 headers.
#[cfg(target_pointer_width = "64")]
const _: () = {
    use std::mem::{offset_of, size_of};

    assert!(size_of::<SpaHook>() == 48);
    assert!(offset_of!(SpaHook, cb) == 16);
    assert!(offset_of!(SpaHook, removed) == 32);
    assert!(size_of::<SpaInterface>() == 32);
    assert!(offset_of!(SpaInterface, cb) == 16);
    assert!(size_of::<SpaDict>() == 16);
    assert!(offset_of!(SpaDict, items) == 8);
    assert!(size_of::<SpaChunk>() == 16);
    assert!(size_of::<SpaData>() == 40);
    assert!(offset_of!(SpaData, maxsize) == 20);
    assert!(offset_of!(SpaData, data) == 24);
    assert!(offset_of!(SpaData, chunk) == 32);
    assert!(size_of::<SpaBuffer>() == 24);
    assert!(offset_of!(SpaBuffer, datas) == 16);

    assert!(size_of::<PwLinkInfo>() == 64);
    assert!(offset_of!(PwLinkInfo, change_mask) == 24);
    assert!(offset_of!(PwLinkInfo, state) == 32);
    assert!(offset_of!(PwLinkInfo, error) == 40);

    assert!(size_of::<SpaIoClock>() == 160);
    assert!(offset_of!(SpaIoClock, nsec) == 72);
    assert!(offset_of!(SpaIoClock, rate) == 80);
    assert!(offset_of!(SpaIoClock, position) == 88);
    assert!(offset_of!(SpaIoClock, duration) == 96);
    assert!(offset_of!(SpaIoClock, next_nsec) == 120);
    assert!(offset_of!(SpaIoClock, xrun) == 152);
    assert!(size_of::<SpaIoVideoSize>() == 40);
    assert!(offset_of!(SpaIoPosition, clock) == 0);
    assert!(offset_of!(SpaIoPosition, video) == 160);
    assert!(offset_of!(SpaIoPosition, offset) == 200);
    assert!(offset_of!(SpaIoPosition, state) == 208);
    assert!(offset_of!(SpaIoPosition, n_segments) == 212);
    // `segments` starts where this head ends.
    assert!(size_of::<SpaIoPosition>() == 216);
};

/// Function pointers loaded from `libpipewire-0.3.so.0`.
pub(super) struct PwApi {
    pub pw_init: unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char),
    pub pw_log_set_level: unsafe extern "C" fn(c_uint),
    pub pw_thread_loop_new:
        unsafe extern "C" fn(*const c_char, *const SpaDict) -> *mut PwThreadLoop,
    pub pw_thread_loop_get_loop: unsafe extern "C" fn(*mut PwThreadLoop) -> *mut PwLoop,
    pub pw_thread_loop_start: unsafe extern "C" fn(*mut PwThreadLoop) -> c_int,
    pub pw_thread_loop_stop: unsafe extern "C" fn(*mut PwThreadLoop),
    pub pw_thread_loop_destroy: unsafe extern "C" fn(*mut PwThreadLoop),
    pub pw_thread_loop_lock: unsafe extern "C" fn(*mut PwThreadLoop),
    pub pw_thread_loop_unlock: unsafe extern "C" fn(*mut PwThreadLoop),
    pub pw_thread_loop_get_time:
        unsafe extern "C" fn(*mut PwThreadLoop, *mut libc::timespec, i64) -> c_int,
    pub pw_thread_loop_timed_wait_full:
        unsafe extern "C" fn(*mut PwThreadLoop, *const libc::timespec) -> c_int,
    pub pw_thread_loop_signal: unsafe extern "C" fn(*mut PwThreadLoop, bool),
    pub pw_context_new:
        unsafe extern "C" fn(*mut PwLoop, *mut PwProperties, usize) -> *mut PwContext,
    pub pw_context_connect:
        unsafe extern "C" fn(*mut PwContext, *mut PwProperties, usize) -> *mut PwCore,
    pub pw_context_destroy: unsafe extern "C" fn(*mut PwContext),
    pub pw_core_disconnect: unsafe extern "C" fn(*mut PwCore) -> c_int,
    pub pw_properties_new_dict: unsafe extern "C" fn(*const SpaDict) -> *mut PwProperties,
    pub pw_proxy_add_listener:
        unsafe extern "C" fn(*mut PwProxy, *mut SpaHook, *const PwProxyEvents, *mut c_void),
    pub pw_proxy_add_object_listener:
        unsafe extern "C" fn(*mut PwProxy, *mut SpaHook, *const c_void, *mut c_void),
    pub pw_proxy_destroy: unsafe extern "C" fn(*mut PwProxy),
    pub pw_filter_new:
        unsafe extern "C" fn(*mut PwCore, *const c_char, *mut PwProperties) -> *mut PwFilter,
    pub pw_filter_add_listener:
        unsafe extern "C" fn(*mut PwFilter, *mut SpaHook, *const PwFilterEvents, *mut c_void),
    pub pw_filter_add_port: unsafe extern "C" fn(
        *mut PwFilter,
        c_uint,
        c_uint,
        usize,
        *mut PwProperties,
        *const *const c_void,
        u32,
    ) -> *mut c_void,
    pub pw_filter_connect:
        unsafe extern "C" fn(*mut PwFilter, c_uint, *const *const c_void, u32) -> c_int,
    pub pw_filter_get_node_id: unsafe extern "C" fn(*mut PwFilter) -> u32,
    pub pw_filter_dequeue_buffer: unsafe extern "C" fn(*mut c_void) -> *mut PwBuffer,
    pub pw_filter_queue_buffer: unsafe extern "C" fn(*mut c_void, *mut PwBuffer) -> c_int,
    pub pw_filter_destroy: unsafe extern "C" fn(*mut PwFilter),
}

static PW_API: OnceLock<Option<PwApi>> = OnceLock::new();

pub(super) fn load_api() -> Option<&'static PwApi> {
    PW_API.get_or_init(try_load_api).as_ref()
}

unsafe fn load_sym<T: Copy>(handle: *mut c_void, name: &CStr) -> Option<T> {
    let ptr = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if ptr.is_null() {
        return None;
    }
    Some(unsafe { std::mem::transmute_copy(&ptr) })
}

fn try_load_api() -> Option<PwApi> {
    let handle = unsafe {
        libc::dlopen(
            c"libpipewire-0.3.so.0".as_ptr(),
            libc::RTLD_NOW | libc::RTLD_LOCAL,
        )
    };
    if handle.is_null() {
        return None;
    }
    let loaded = unsafe {
        Some(PwApi {
            pw_init: load_sym(handle, c"pw_init")?,
            pw_log_set_level: load_sym(handle, c"pw_log_set_level")?,
            pw_thread_loop_new: load_sym(handle, c"pw_thread_loop_new")?,
            pw_thread_loop_get_loop: load_sym(handle, c"pw_thread_loop_get_loop")?,
            pw_thread_loop_start: load_sym(handle, c"pw_thread_loop_start")?,
            pw_thread_loop_stop: load_sym(handle, c"pw_thread_loop_stop")?,
            pw_thread_loop_destroy: load_sym(handle, c"pw_thread_loop_destroy")?,
            pw_thread_loop_lock: load_sym(handle, c"pw_thread_loop_lock")?,
            pw_thread_loop_unlock: load_sym(handle, c"pw_thread_loop_unlock")?,
            pw_thread_loop_get_time: load_sym(handle, c"pw_thread_loop_get_time")?,
            pw_thread_loop_timed_wait_full: load_sym(handle, c"pw_thread_loop_timed_wait_full")?,
            pw_thread_loop_signal: load_sym(handle, c"pw_thread_loop_signal")?,
            pw_context_new: load_sym(handle, c"pw_context_new")?,
            pw_context_connect: load_sym(handle, c"pw_context_connect")?,
            pw_context_destroy: load_sym(handle, c"pw_context_destroy")?,
            pw_core_disconnect: load_sym(handle, c"pw_core_disconnect")?,
            pw_properties_new_dict: load_sym(handle, c"pw_properties_new_dict")?,
            pw_proxy_add_listener: load_sym(handle, c"pw_proxy_add_listener")?,
            pw_proxy_add_object_listener: load_sym(handle, c"pw_proxy_add_object_listener")?,
            pw_proxy_destroy: load_sym(handle, c"pw_proxy_destroy")?,
            pw_filter_new: load_sym(handle, c"pw_filter_new")?,
            pw_filter_add_listener: load_sym(handle, c"pw_filter_add_listener")?,
            pw_filter_add_port: load_sym(handle, c"pw_filter_add_port")?,
            pw_filter_connect: load_sym(handle, c"pw_filter_connect")?,
            pw_filter_get_node_id: load_sym(handle, c"pw_filter_get_node_id")?,
            pw_filter_dequeue_buffer: load_sym(handle, c"pw_filter_dequeue_buffer")?,
            pw_filter_queue_buffer: load_sym(handle, c"pw_filter_queue_buffer")?,
            pw_filter_destroy: load_sym(handle, c"pw_filter_destroy")?,
        })
    };
    let Some(api) = loaded else {
        unsafe {
            libc::dlclose(handle);
        }
        return None;
    };
    // SAFETY: `pw_init` accepts null arguments.
    unsafe { (api.pw_init)(ptr::null_mut(), ptr::null_mut()) };
    silence_log(&api);
    Some(api)
}

/// Keep libpipewire off stderr, which is the Studio's screen, unless the user
/// asked for its log. Each new context applies `log.level` from the client
/// configuration, so this must also follow `pw_context_new`.
pub(super) fn silence_log(api: &PwApi) {
    if std::env::var_os("PIPEWIRE_DEBUG").is_none() {
        // SAFETY: the level is a plain value and the library stays loaded.
        unsafe { (api.pw_log_set_level)(SPA_LOG_LEVEL_NONE) };
    }
}

pub(super) unsafe fn core_add_listener(
    core: *mut PwCore,
    listener: *mut SpaHook,
    events: *const PwCoreEvents,
    data: *mut c_void,
) -> c_int {
    unsafe {
        let iface = &*(core as *const SpaInterface);
        let methods = &*(iface.cb.funcs as *const PwCoreMethods);
        match methods.add_listener {
            Some(func) => func(iface.cb.data, listener, events, data),
            None => -libc::ENOTSUP,
        }
    }
}

pub(super) unsafe fn core_sync(core: *mut PwCore, id: u32, seq: c_int) -> c_int {
    unsafe {
        let iface = &*(core as *const SpaInterface);
        let methods = &*(iface.cb.funcs as *const PwCoreMethods);
        match methods.sync {
            Some(func) => func(iface.cb.data, id, seq),
            None => -libc::ENOTSUP,
        }
    }
}

pub(super) unsafe fn core_get_registry(core: *mut PwCore) -> *mut PwRegistry {
    unsafe {
        let iface = &*(core as *const SpaInterface);
        let methods = &*(iface.cb.funcs as *const PwCoreMethods);
        match methods.get_registry {
            Some(func) => func(iface.cb.data, PW_VERSION_REGISTRY, 0),
            None => ptr::null_mut(),
        }
    }
}

pub(super) unsafe fn core_create_object(
    core: *mut PwCore,
    factory_name: &CStr,
    type_name: &CStr,
    version: u32,
    props: *const SpaDict,
) -> *mut PwProxy {
    unsafe {
        let iface = &*(core as *const SpaInterface);
        let methods = &*(iface.cb.funcs as *const PwCoreMethods);
        match methods.create_object {
            Some(func) => func(
                iface.cb.data,
                factory_name.as_ptr(),
                type_name.as_ptr(),
                version,
                props,
                0,
            ) as *mut PwProxy,
            None => ptr::null_mut(),
        }
    }
}

pub(super) unsafe fn registry_add_listener(
    registry: *mut PwRegistry,
    listener: *mut SpaHook,
    events: *const PwRegistryEvents,
    data: *mut c_void,
) -> c_int {
    unsafe {
        let iface = &*(registry as *const SpaInterface);
        let methods = &*(iface.cb.funcs as *const PwRegistryMethods);
        match methods.add_listener {
            Some(func) => func(iface.cb.data, listener, events, data),
            None => -libc::ENOTSUP,
        }
    }
}

/// Read a string property from a `SpaDict` without allocating.
pub(super) unsafe fn dict_get<'a>(dict: *const SpaDict, key: &str) -> Option<&'a str> {
    if dict.is_null() {
        return None;
    }
    unsafe {
        let dict = &*dict;
        if dict.items.is_null() || dict.n_items == 0 {
            return None;
        }
        let items = std::slice::from_raw_parts(dict.items, dict.n_items as usize);
        for item in items {
            if item.key.is_null() || item.value.is_null() {
                continue;
            }
            if CStr::from_ptr(item.key).to_str().ok() == Some(key) {
                return CStr::from_ptr(item.value).to_str().ok();
            }
        }
    }
    None
}

/// Sanitize a string for CString conversion by replacing interior NUL bytes.
pub(super) fn to_cstring(text: &str) -> CString {
    match CString::new(text) {
        Ok(c) => c,
        Err(_) => {
            let cleaned: Vec<u8> = text
                .bytes()
                .map(|byte| if byte == 0 { b'?' } else { byte })
                .collect();
            CString::new(cleaned).unwrap_or_default()
        }
    }
}

/// Allocate a `PwProperties` from key/value string pairs using the non-variadic
/// `pw_properties_new_dict` entry point.
pub(super) unsafe fn make_properties(api: &PwApi, pairs: &[(&str, &str)]) -> *mut PwProperties {
    let owned: Vec<(CString, CString)> = pairs
        .iter()
        .map(|(k, v)| (to_cstring(k), to_cstring(v)))
        .collect();
    let items: Vec<SpaDictItem> = owned
        .iter()
        .map(|(k, v)| SpaDictItem {
            key: k.as_ptr(),
            value: v.as_ptr(),
        })
        .collect();
    let dict = SpaDict {
        flags: 0,
        n_items: items.len() as u32,
        items: items.as_ptr(),
    };
    unsafe { (api.pw_properties_new_dict)(&dict) }
}
