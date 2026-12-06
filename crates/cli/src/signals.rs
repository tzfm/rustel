//! Exit codes, OS signal handlers, interrupt watchers, and main-thread pumping.

#[allow(unused_imports)]
use super::*;

/// Exit codes, as a contract rather than an accident.
///
/// A caller can only react to a failure it can identify, and "non-zero" is not
/// an identification. `2` is left to clap for usage errors, and `128 + signal`
/// is the shell convention for a signalled exit.
pub(crate) mod exit {
    /// The source, the pattern or the environment was wrong.
    pub const FAILURE: u8 = 1;
    /// A limit refused the work: shorter window, thinner pattern, retry.
    pub const RESOURCE_LIMIT: u8 = 3;
    /// The filesystem said no.
    pub const IO: u8 = 4;
    /// Native audio host/device discovery or playback failed.
    pub const AUDIO: u8 = 5;
}

/// The signal that requested shutdown, or zero before any signal arrives.
///
/// The Unix handler only updates atomics. Allocation, locking, and I/O
/// must remain outside the signal handler.
pub(crate) static INTERRUPTED: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
/// Stop signal count. The first stops the set and lets its tail ring out;
/// a second skips the remaining wait.
#[cfg(any(unix, windows, feature = "device-audio"))]
pub(crate) static INTERRUPT_COUNT: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);
/// Set when the run has finished and the process is free to end.
///
/// Read only by Windows' console handler for the CLOSING events, where the
/// process dies the moment the handler returns and the only way to keep a
/// shutdown is to stand in front of it.
#[cfg(windows)]
pub(crate) static SHUTDOWN_SETTLED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// Same signal as a boolean for bounded evaluators whose interrupt callback
/// must be able to observe cancellation without depending on CLI globals.
pub(crate) static EVALUATION_CANCELLED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Read only by the ring-out below, which the device build owns.
#[cfg(feature = "device-audio")]
pub(crate) fn interrupt_count() -> u32 {
    INTERRUPT_COUNT.load(std::sync::atomic::Ordering::SeqCst)
}

/// Let a stopped mix fall quiet before closing the stream.
///
/// The tail wait ends on sustained silence, another stop signal, or its cap.
/// A separate bounded wait lets already-rendered audio reach the device.
#[cfg(feature = "device-audio")]
pub(crate) fn drain_tail_after_stop(device: &rustel_audio::LiveScalarDevice, output: LiveOutput) {
    const FLOOR: f32 = 1e-4;
    const HOLD: std::time::Duration = std::time::Duration::from_millis(120);
    const CAP: std::time::Duration = std::time::Duration::from_secs(8);
    let began = interrupt_count();
    // Explain the drain before waiting and advertise how to interrupt it.
    // Keep this at default verbosity so shutdown does not look stalled.
    output.event(
        LiveDetail::Essential,
        serde_json::json!({
            "stopping": {
                "message": "letting the tail ring out - Ctrl-C again to quit now",
            }
        }),
    );
    // The tap is off during ordinary playback so the callback does no
    // per-sample atomic work; shutdown is exactly when that cost is free.
    device.set_analysis_enabled(true);
    let started = std::time::Instant::now();
    let mut quiet_since: Option<std::time::Instant> = None;
    let mut window = [0.0f32; rustel_audio::LIVE_ANALYSIS_WINDOW_SAMPLES];
    let mut stopped_early = false;
    while started.elapsed() < CAP {
        if interrupt_count() > began {
            stopped_early = true;
            break;
        }
        if device.copy_analysis_window(&mut window).is_some() {
            let peak = window.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
            if peak < FLOOR {
                match quiet_since {
                    Some(since) if since.elapsed() >= HOLD => break,
                    Some(_) => {}
                    None => quiet_since = Some(std::time::Instant::now()),
                }
            } else {
                quiet_since = None;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // The analysis tap observes rendered frames ahead of device playback.
    // Let queued audio finish before closing the stream, unless another
    // stop signal skips this wait.
    let mut flushed_ms = 0u128;
    if !stopped_early {
        // Re-read latency because the device buffer can deepen during shutdown.
        let flush_started = std::time::Instant::now();
        loop {
            let target = (std::time::Duration::from_nanos(device.report().playback_latency_nanos)
                + std::time::Duration::from_millis(20))
            .min(std::time::Duration::from_millis(500));
            if flush_started.elapsed() >= target || interrupt_count() > began {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        flushed_ms = flush_started.elapsed().as_millis();
    }
    device.set_analysis_enabled(false);
    output.event(
        LiveDetail::Verbose,
        serde_json::json!({
            "stopped": {
                "tail_ms": started.elapsed().as_millis(),
                "flushed_ms": flushed_ms,
                "cut_short": stopped_early,
                "message": if stopped_early {
                    "stopped now"
                } else {
                    "let the tail ring out; press Ctrl-C again to quit sooner"
                },
            }
        }),
    );
}

pub(crate) fn interrupted_by() -> Option<i32> {
    match INTERRUPTED.load(std::sync::atomic::Ordering::SeqCst) {
        0 => None,
        signal => Some(signal),
    }
}

#[cfg(unix)]
extern "C" fn on_signal(signal: i32) {
    // Async-signal-safe: atomic operations only; no allocation, lock, or I/O.
    INTERRUPTED.store(signal, std::sync::atomic::Ordering::SeqCst);
    INTERRUPT_COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    EVALUATION_CANCELLED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Record SIGINT, SIGTERM and SIGHUP instead of letting them end the process.
///
/// The default disposition terminates the process immediately, so the
/// scheduler does not stop cleanly. A recorded signal lets the ordinary
/// cancellation path run: the same `Transport::stop` a library caller uses.
///
/// SIGHUP is included because closing the terminal window sends it. Without
/// a handler, a closed window can end the studio between two debounced
/// writes and lose the scene that is being typed.
///
/// Unix only. Windows has console control events instead; the handler below
/// records them.
#[cfg(unix)]
pub(crate) fn install_signal_handlers() {
    // SAFETY: `on_signal` is async-signal-safe (only atomic operations), and
    // `signal` is being used exactly as intended.
    unsafe {
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGHUP, on_signal as *const () as libc::sighandler_t);
    }
}

/// Which stop a Windows console event is, or `None` for one that is not ours.
///
/// Windows numbers nothing, so the Unix numbers are borrowed: a caller
/// reading the exit code sees the 130 it already knows for an interrupt, 129
/// for a closed window, 143 for a logoff or shutdown.
#[cfg(windows)]
pub(crate) fn console_event_signal(event: u32) -> Option<i32> {
    use windows_sys::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
    };
    const SIGHUP: i32 = 1;
    const SIGINT: i32 = 2;
    const SIGTERM: i32 = 15;
    match event {
        CTRL_C_EVENT | CTRL_BREAK_EVENT => Some(SIGINT),
        CTRL_CLOSE_EVENT => Some(SIGHUP),
        CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT => Some(SIGTERM),
        _ => None,
    }
}

/// Whether a console event ends the process the moment the handler returns.
///
/// The two interrupts do not: they are a request, and a handler that answers
/// TRUE leaves the process running. The three closing ones do, which is why
/// they are the only ones that wait.
#[cfg(windows)]
pub(crate) fn console_event_closes(event: u32) -> bool {
    use windows_sys::Win32::System::Console::{
        CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
    };
    matches!(
        event,
        CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT
    )
}

/// Install the Windows console control handler, as the Unix handler records signals.
///
/// Windows delivers these events on a thread that it creates. The handler
/// makes the same atomic stores as the Unix handler, so the transport
/// watcher, the tail drain and the `128 + signal` exit need no platform code.
/// Without a handler, the default one ends the process on the first Ctrl-C:
/// the scheduler does not stop and `drain_tail_after_stop` does not run.
///
/// ```text
/// CTRL_C, CTRL_BREAK            record -> return TRUE -> process continues
/// CTRL_CLOSE, LOGOFF, SHUTDOWN  record -> wait for SHUTDOWN_SETTLED or
///                               CLOSE_GRACE -> return TRUE -> process ends
/// ```
///
/// An interrupt is a request: after TRUE the default handler does not run, so
/// the first stop lets the tail ring out and a second one skips the wait
/// through `INTERRUPT_COUNT`. A closing event is not a request: Windows ends
/// the process when the handler returns or when its own time limit expires.
#[cfg(windows)]
pub(crate) fn install_signal_handlers() {
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;

    /// Shorter than the five seconds Windows is documented to allow, because
    /// that allowance is a registry value somebody may have lowered and being
    /// killed halfway through a shutdown is worse than cutting it short.
    const CLOSE_GRACE: std::time::Duration = std::time::Duration::from_millis(2_500);

    unsafe extern "system" fn on_console_event(event: u32) -> windows_sys::core::BOOL {
        let Some(signal) = console_event_signal(event) else {
            // Not ours: let the next handler have it.
            return 0;
        };
        // The same atomic updates the Unix handler makes, in the same order.
        INTERRUPTED.store(signal, std::sync::atomic::Ordering::SeqCst);
        INTERRUPT_COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        EVALUATION_CANCELLED.store(true, std::sync::atomic::Ordering::SeqCst);
        if console_event_closes(event) {
            // Unlike the Unix handler this one may block: it is the OS's
            // thread, not ours, and returning from it is what kills us.
            let until = std::time::Instant::now() + CLOSE_GRACE;
            while !SHUTDOWN_SETTLED.load(std::sync::atomic::Ordering::SeqCst)
                && std::time::Instant::now() < until
            {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        1
    }

    // A failure here is not worth ending a run over: it means this process
    // has no console (a service, a detached GUI launch), where there is no
    // Ctrl-C to receive in the first place.
    let _ = unsafe { SetConsoleCtrlHandler(Some(on_console_event), 1) };
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn install_signal_handlers() {}

/// Watch for a recorded signal and stop the transport when one arrives.
///
/// The handler cannot do this itself, so a thread polls. Returns a guard that
/// ends the thread; polling at 10ms bounds the delay between the signal and the
/// stop without spinning.
pub(crate) fn watch_for_interrupt(
    transport: std::sync::Arc<rustel_scheduler::Transport>,
) -> InterruptWatcher {
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = done.clone();
    let handle = std::thread::spawn(move || {
        while !flag.load(std::sync::atomic::Ordering::Acquire) {
            // Reapply the stop each poll: `play` can call `transport.start()`
            // after an early signal, clearing an earlier stop.
            if interrupted_by().is_some() {
                transport.stop();
            }
            if flag.load(std::sync::atomic::Ordering::Acquire) {
                break;
            }
            std::thread::park_timeout(std::time::Duration::from_millis(10));
        }
    });
    InterruptWatcher {
        done,
        handle: Some(handle),
    }
}

pub(crate) struct InterruptWatcher {
    pub(crate) done: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(crate) handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for InterruptWatcher {
    fn drop(&mut self) {
        self.done.store(true, std::sync::atomic::Ordering::Release);
        // Unpark and join so exit returns immediately instead of waiting out
        // the 10ms poll timeout, while still releasing the transport cleanly.
        if let Some(handle) = self.handle.take() {
            handle.thread().unpark();
            let _ = handle.join();
        }
    }
}

pub(crate) fn exit_code_for(kind: &str) -> u8 {
    match kind {
        "resource-limit" => exit::RESOURCE_LIMIT,
        "io" => exit::IO,
        "audio" => exit::AUDIO,
        // Handled in `main`, which maps it to 128 + signal so an interrupted
        // run is distinguishable from a failed one.
        "interrupted" => exit::FAILURE,
        _ => exit::FAILURE,
    }
}

/// Serves the macOS main thread's pads, plugins and video windows while
/// `runs` says the work is not done: the pads arrive through its run loop,
/// each plugin is created and released on the thread itself, and a window
/// exists only there. All are no-ops where the system asks nothing of the
/// main thread.
#[cfg(any(
    feature = "gamepad",
    feature = "vst",
    all(feature = "studio", feature = "video")
))]
pub(crate) fn pump_the_main_thread(runs: impl Fn() -> bool) {
    #[cfg(feature = "gamepad")]
    let pads = rustel_runtime::gamepad::needs_the_main_thread();
    #[cfg(not(feature = "gamepad"))]
    let pads = false;
    #[cfg(feature = "vst")]
    let plugins = rustel_runtime::vst::needs_the_main_thread();
    #[cfg(not(feature = "vst"))]
    let plugins = false;
    #[cfg(all(feature = "studio", feature = "video"))]
    let windows = rustel_studio::app::video_window::needs_the_main_thread();
    #[cfg(not(all(feature = "studio", feature = "video")))]
    let windows = false;
    while (pads || plugins || windows) && runs() {
        #[cfg(feature = "gamepad")]
        rustel_runtime::gamepad::pump();
        #[cfg(feature = "vst")]
        rustel_runtime::vst::pump_main();
        #[cfg(all(feature = "studio", feature = "video"))]
        rustel_studio::app::video_window::pump_main();
        std::thread::sleep(std::time::Duration::from_millis(4));
    }
}

#[cfg(feature = "studio")]
pub(crate) fn watch_for_studio_interrupt(
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> InterruptWatcher {
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = done.clone();
    let handle = std::thread::spawn(move || {
        while !flag.load(std::sync::atomic::Ordering::SeqCst) {
            if interrupted_by().is_some() {
                cancelled.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    });
    InterruptWatcher {
        done,
        handle: Some(handle),
    }
}
