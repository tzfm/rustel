/*
state.rs - State that PipeWire callbacks reach through raw pointers
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

//! Ownership of the state that PipeWire keeps raw pointers to, and the
//! callbacks of a connection.

use std::cell::{Cell, RefCell, UnsafeCell};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ops::Deref;
use std::ptr::NonNull;
use std::sync::{Arc, OnceLock};

use super::abi::{PW_ID_CORE, PwThreadLoop, SpaDict, SpaHook};
use super::registry::Registry;

/// Owns an allocation that C keeps raw pointers to.
///
/// A `Box` claims unique access each time it moves, which invalidates those
/// pointers. This owner moves only a pointer, and gives out only shared
/// references. State that changes lives in a cell.
pub(super) struct CallbackState<T>(NonNull<T>);

impl<T> CallbackState<T> {
    pub(super) fn new(value: T) -> Self {
        Self(NonNull::from(Box::leak(Box::new(value))))
    }

    /// The `data` argument of the callbacks, valid until the owner drops.
    pub(super) fn as_data(&self) -> *mut c_void {
        self.0.as_ptr().cast()
    }
}

impl<T> Deref for CallbackState<T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: the allocation lives until `drop`, and nothing makes a
        // mutable reference to the whole of it.
        unsafe { self.0.as_ref() }
    }
}

impl<T> Drop for CallbackState<T> {
    fn drop(&mut self) {
        // SAFETY: the pointer came from a `Box`. The owner has stopped every
        // callback before this runs.
        drop(unsafe { Box::from_raw(self.0.as_ptr()) });
    }
}

/// The first failure of a connection, kept for good. Any thread may use it.
#[derive(Clone, Default)]
pub(crate) struct Failure(Arc<OnceLock<String>>);

impl Failure {
    pub(super) fn record(&self, reason: impl Into<String>) {
        let _ = self.0.set(reason.into());
    }

    /// Record the text of a PipeWire error, or its number without one.
    ///
    /// # Safety
    /// `message` must be null or a valid C string.
    pub(super) unsafe fn record_error(&self, code: c_int, message: *const c_char) {
        if message.is_null() {
            self.record(format!("PipeWire error {code}"));
        } else {
            self.record(unsafe { CStr::from_ptr(message) }.to_string_lossy());
        }
    }

    pub(crate) fn get(&self) -> Option<&str> {
        self.0.get().map(String::as_str)
    }
}

/// Wakes the thread that waits on a thread loop.
#[derive(Clone, Copy)]
pub(super) struct Waker {
    pub signal: unsafe extern "C" fn(*mut PwThreadLoop, bool),
    pub thread_loop: *mut PwThreadLoop,
}

impl Waker {
    /// # Safety
    /// The caller must hold the loop lock, as every loop callback does.
    pub(super) unsafe fn wake(&self) {
        unsafe { (self.signal)(self.thread_loop, false) };
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RoundTrip {
    Idle,
    Waiting(c_int),
    Done,
}

/// State of one connection. Only the holder of the loop lock may use it,
/// except `failure`.
pub(super) struct ConnectionState {
    pub core_hook: UnsafeCell<SpaHook>,
    pub registry_hook: UnsafeCell<SpaHook>,
    pub registry: RefCell<Registry>,
    pub failure: Failure,
    /// Set once the connection serves a port. Until then every error fails
    /// the setup. After that only a lost connection is an error here, and
    /// the filter and the link report their own.
    pub ready: Cell<bool>,
    round_trip: Cell<RoundTrip>,
    waker: Waker,
}

impl ConnectionState {
    pub(super) fn new(waker: Waker, failure: Failure) -> Self {
        Self {
            core_hook: UnsafeCell::new(SpaHook::zeroed()),
            registry_hook: UnsafeCell::new(SpaHook::zeroed()),
            registry: RefCell::default(),
            failure,
            ready: Cell::new(false),
            round_trip: Cell::new(RoundTrip::Idle),
            waker,
        }
    }

    pub(super) fn begin_round_trip(&self, seq: c_int) {
        self.round_trip.set(RoundTrip::Waiting(seq));
    }

    pub(super) fn round_trip_done(&self) -> bool {
        self.round_trip.get() == RoundTrip::Done
    }
}

// SAFETY, for every callback below: `data` is the `as_data` pointer of a live
// `CallbackState<ConnectionState>`, and PipeWire holds the loop lock.

pub(super) unsafe extern "C" fn core_done(data: *mut c_void, id: u32, seq: c_int) {
    let state = unsafe { &*data.cast::<ConnectionState>() };
    if id == PW_ID_CORE && state.round_trip.get() == RoundTrip::Waiting(seq) {
        state.round_trip.set(RoundTrip::Done);
        unsafe { state.waker.wake() };
    }
}

pub(super) unsafe extern "C" fn core_error(
    data: *mut c_void,
    id: u32,
    _seq: c_int,
    res: c_int,
    message: *const c_char,
) {
    let state = unsafe { &*data.cast::<ConnectionState>() };
    if !state.ready.get() || (id == PW_ID_CORE && res == -libc::EPIPE) {
        unsafe {
            state.failure.record_error(res, message);
            state.waker.wake();
        }
    }
}

pub(super) unsafe extern "C" fn registry_global(
    data: *mut c_void,
    id: u32,
    _permissions: u32,
    kind: *const c_char,
    _version: u32,
    props: *const SpaDict,
) {
    let state = unsafe { &*data.cast::<ConnectionState>() };
    if let Ok(kind) = unsafe { CStr::from_ptr(kind) }.to_str() {
        unsafe {
            state.registry.borrow_mut().add(id, kind, props);
            state.waker.wake();
        }
    }
}

pub(super) unsafe extern "C" fn registry_global_remove(data: *mut c_void, id: u32) {
    let state = unsafe { &*data.cast::<ConnectionState>() };
    state.registry.borrow_mut().remove(id);
}

#[cfg(test)]
mod tests {
    use std::ptr;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::super::abi::{SpaList, spa_hook_remove};
    use super::super::registry::tests::with_dict;
    use super::*;
    use crate::PortDirection;

    static WAKES: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn count_wake(_: *mut PwThreadLoop, _: bool) {
        WAKES.fetch_add(1, Ordering::Relaxed);
    }

    /// What a C library keeps: the callback data, and a list that links the
    /// hook. The joins below stand in for the loop lock.
    struct Library {
        data: *mut c_void,
        hook: *mut SpaHook,
        list: *mut SpaList,
    }

    unsafe impl Send for Library {}

    impl Library {
        unsafe fn register(state: &CallbackState<ConnectionState>) -> Self {
            let hook = state.core_hook.get();
            let list = Box::into_raw(Box::new(SpaList {
                next: ptr::null_mut(),
                prev: ptr::null_mut(),
            }));
            unsafe {
                let link = &raw mut (*hook).link;
                *list = SpaList {
                    next: link,
                    prev: link,
                };
                *link = SpaList {
                    next: list,
                    prev: list,
                };
            }
            Self {
                data: state.as_data(),
                hook,
                list,
            }
        }

        unsafe fn call_back(&self) {
            unsafe {
                core_done(self.data, PW_ID_CORE, 7);
                let kind = c"PipeWire:Interface:Node".as_ptr();
                with_dict(&[("node.name", "synth")], |props| {
                    registry_global(self.data, 1, 0, kind, 3, props);
                });
                let kind = c"PipeWire:Interface:Port".as_ptr();
                let port = [
                    ("format.dsp", "8 bit raw midi"),
                    ("node.id", "1"),
                    ("port.name", "in"),
                    ("port.direction", "in"),
                ];
                with_dict(&port, |props| {
                    registry_global(self.data, 2, 0, kind, 3, props);
                });
                (*self.hook).priv_ = self.data;
            }
        }
    }

    #[test]
    fn callbacks_reach_their_state_after_the_owner_moves() {
        let failure = Failure::default();
        let waker = Waker {
            signal: count_wake,
            thread_loop: ptr::null_mut(),
        };
        let state = CallbackState::new(ConnectionState::new(waker, failure.clone()));
        let library = unsafe { Library::register(&state) };
        state.begin_round_trip(7);

        // Each move would invalidate the library's pointers into a `Box`.
        let moved = Box::new(Some(state));
        let library = std::thread::spawn(move || {
            let library = library;
            unsafe { library.call_back() };
            library
        })
        .join()
        .expect("callback thread");
        let state = moved.expect("the owner");

        assert!(state.round_trip_done());
        assert!(WAKES.load(Ordering::Relaxed) >= 3);
        assert_eq!(
            state
                .registry
                .borrow()
                .visible(PortDirection::Output, false)[0]
                .name,
            "synth:in"
        );

        unsafe {
            state.ready.set(true);
            core_error(library.data, 5, 0, -libc::ENOENT, ptr::null());
            assert_eq!(failure.get(), None, "another object's error");
            core_error(library.data, PW_ID_CORE, 0, -libc::EPIPE, c"gone".as_ptr());
            core_error(library.data, PW_ID_CORE, 0, -libc::EPIPE, c"later".as_ptr());
            registry_global_remove(library.data, 2);

            spa_hook_remove(library.hook);
            assert_eq!((*library.list).next, library.list);
            drop(Box::from_raw(library.list));
        }
        drop(state);
        assert_eq!(failure.get(), Some("gone"), "the first failure stays");
    }

    #[test]
    fn a_failure_during_setup_outlives_a_finished_round_trip() {
        let failure = Failure::default();
        let waker = Waker {
            signal: count_wake,
            thread_loop: ptr::null_mut(),
        };
        let state = CallbackState::new(ConnectionState::new(waker, failure.clone()));
        unsafe {
            state.begin_round_trip(1);
            core_done(state.as_data(), PW_ID_CORE, 1);
            core_error(state.as_data(), 4, 0, -libc::EINVAL, c"no link".as_ptr());
            state.begin_round_trip(2);
            core_done(state.as_data(), PW_ID_CORE, 2);
        }
        assert_eq!(failure.get(), Some("no link"));
    }
}
