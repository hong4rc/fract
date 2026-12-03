//! Key bindings through an active event tap on its own thread.
//!
//! The tap sees every key press on the system, so its callback does as little
//! as possible: one lookup in an immutable binding table, then it hands the
//! command to the daemon and swallows the key. A slow callback delays all
//! typing on the Mac (measured in phase 0), so nothing in it can block: the
//! table is read with `try_lock`, and on the rare contention (a config reload
//! at that instant) the key simply passes through.
//!
//! The tap exists only while Fract manages windows. With no bindings it is
//! switched off, so it costs nothing and sees nothing.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;

use fract_core::command::Command;
use fract_core::keys::Bindings;
use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, kCFRunLoopDefaultMode};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventTapProxy, CGEventType,
};

use crate::log;

/// Where matched commands go (a binding can run several, in order).
pub type CommandSink = Arc<dyn Fn(Vec<Command>) + Send + Sync>;

static BINDINGS: Mutex<Option<Arc<Bindings>>> = Mutex::new(None);
static SINK: OnceLock<CommandSink> = OnceLock::new();
static PORT: AtomicPtr<CFMachPort> = AtomicPtr::new(std::ptr::null_mut());
/// An app that should get every key is in front.
static PAUSED: AtomicBool = AtomicBool::new(false);
/// Key codes whose key-down was swallowed, so their key-up is swallowed too.
static SWALLOWED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Starts listening for `bindings`, or stops with `None` or an empty table.
/// The tap thread is created the first time it is needed.
pub fn set_bindings(bindings: Option<Arc<Bindings>>, sink: &CommandSink) -> Result<(), String> {
    let active = bindings.as_ref().is_some_and(|b| !b.is_empty());
    *BINDINGS.lock().unwrap_or_else(|e| e.into_inner()) = bindings;
    // Forget keys held across the change, so no later key-up is swallowed.
    for slot in &SWALLOWED {
        slot.store(0, Ordering::Relaxed);
    }
    if active {
        start(sink)?;
    }
    if let Some(port) = NonNull::new(PORT.load(Ordering::Acquire)) {
        CGEvent::tap_enable(unsafe { port.as_ref() }, active);
    }
    Ok(())
}

/// Lets every key through while `paused` (exclude-bindings-for-apps).
pub fn set_paused(paused: bool) {
    PAUSED.store(paused, Ordering::Relaxed);
}

fn start(sink: &CommandSink) -> Result<(), String> {
    if !PORT.load(Ordering::Acquire).is_null() {
        return Ok(());
    }
    let _ = SINK.set(sink.clone());
    let (tx, rx) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("event tap".into())
        .spawn(move || {
            let mask = (1u64 << CGEventType::KeyDown.0) | (1u64 << CGEventType::KeyUp.0);
            let port = unsafe {
                CGEvent::tap_create(
                    CGEventTapLocation::SessionEventTap,
                    CGEventTapPlacement::HeadInsertEventTap,
                    CGEventTapOptions::Default,
                    mask,
                    Some(callback),
                    std::ptr::null_mut(),
                )
            };
            let Some(port) = port else {
                let _ = tx.send(Err("macOS refused the keyboard event tap (is Accessibility on for Fract?)".into()));
                return;
            };
            let Some(source) = CFMachPort::new_run_loop_source(None, Some(&port), 0) else {
                let _ = tx.send(Err("cannot attach the event tap to a run loop".into()));
                return;
            };
            let run_loop = CFRunLoop::current().expect("every thread has a run loop");
            run_loop.add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
            // Kept for the life of the daemon, so `PORT` can never dangle,
            // even if the run loop below were to return.
            let port = CFRetained::into_raw(port);
            PORT.store(port.as_ptr(), Ordering::Release);
            let _ = tx.send(Ok(()));
            log!("listening for key bindings");
            CFRunLoop::run();
            log!("the event tap's run loop ended; key bindings stop working");
        })
        .map_err(|e| format!("cannot start the event tap thread: {e}"))?;
    rx.recv().map_err(|_| "the event tap thread ended early".to_string())?
}

fn swallowed_slot(code: u16) -> Option<(&'static AtomicU64, u64)> {
    let code = code as usize;
    (code < 128).then(|| (&SWALLOWED[code / 64], 1u64 << (code % 64)))
}

unsafe extern "C-unwind" fn callback(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    _user: *mut c_void,
) -> *mut CGEvent {
    if kind == CGEventType::TapDisabledByTimeout || kind == CGEventType::TapDisabledByUserInput {
        // macOS switches a tap off when a callback is too slow. Switch it back
        // on unless Fract itself turned it off. A busy lock means bindings
        // are being changed right now; that change sets the tap's state.
        let wanted = BINDINGS.try_lock().map(|b| b.as_ref().is_some_and(|b| !b.is_empty())).unwrap_or(false);
        // Without the Accessibility permission a tap can hold up typing:
        // it stays off then (the daemon stops tiling when it notices).
        if wanted
            && crate::is_trusted()
            && let Some(port) = NonNull::new(PORT.load(Ordering::Acquire))
        {
            CGEvent::tap_enable(unsafe { port.as_ref() }, true);
        }
        return event.as_ptr();
    }
    let ev = unsafe { event.as_ref() };
    let code = CGEvent::integer_value_field(Some(ev), CGEventField::KeyboardEventKeycode) as u16;
    if kind == CGEventType::KeyUp {
        if let Some((slot, bit)) = swallowed_slot(code)
            && slot.fetch_and(!bit, Ordering::Relaxed) & bit != 0
        {
            return std::ptr::null_mut();
        }
        return event.as_ptr();
    }
    if kind != CGEventType::KeyDown || PAUSED.load(Ordering::Relaxed) {
        return event.as_ptr();
    }
    let Some(bindings) = BINDINGS.try_lock().ok().and_then(|b| b.clone()) else { return event.as_ptr() };
    let Some(command) = bindings.find(code, CGEvent::flags(Some(ev)).0) else {
        // This press goes through, so its release must too.
        if let Some((slot, bit)) = swallowed_slot(code) {
            slot.fetch_and(!bit, Ordering::Relaxed);
        }
        return event.as_ptr();
    };
    if let Some(sink) = SINK.get() {
        sink(command.to_vec());
    }
    if let Some((slot, bit)) = swallowed_slot(code) {
        slot.fetch_or(bit, Ordering::Relaxed);
    }
    std::ptr::null_mut()
}
