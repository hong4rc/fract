//! Spike: an active event tap on its own thread. Swallows one test combo
//! (Control+Option+Command+Shift+J), reports which side's modifiers were
//! held, and re-enables itself when macOS disables it. It never records which
//! other keys are typed, only a count.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use objc2_core_foundation::{kCFRunLoopDefaultMode, CFMachPort, CFRetained, CFRunLoop};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType,
};

use crate::log;

const KEY_J: u16 = 38;
// Device-dependent modifier bits from IOKit's NX_DEVICE*KEYMASK; they tell left from right.
const SIDES: &[(u64, &str)] = &[
    (0x0000_0001, "left-control"), (0x0000_2000, "right-control"),
    (0x0000_0002, "left-shift"), (0x0000_0004, "right-shift"),
    (0x0000_0008, "left-command"), (0x0000_0010, "right-command"),
    (0x0000_0020, "left-option"), (0x0000_0040, "right-option"),
];

static TAP: AtomicPtr<CFMachPort> = AtomicPtr::new(std::ptr::null_mut());
static SLOW: AtomicBool = AtomicBool::new(false);
static OTHER_KEYS: AtomicU64 = AtomicU64::new(0);
static HITS: AtomicU64 = AtomicU64::new(0);

extern "C" {
    fn IsSecureEventInputEnabled() -> u8;
    fn EnableSecureEventInput() -> i32;
    fn DisableSecureEventInput() -> i32;
}
#[link(name = "Carbon", kind = "framework")]
extern "C" {}

fn hyper() -> CGEventFlags {
    CGEventFlags::MaskControl | CGEventFlags::MaskAlternate | CGEventFlags::MaskCommand | CGEventFlags::MaskShift
}

pub fn run(secs: u64, self_test: bool, secure: bool, slow: bool) {
    SLOW.store(slow, Ordering::Relaxed);
    if secure {
        log!("tap: EnableSecureEventInput -> {}", unsafe { EnableSecureEventInput() });
    }
    let tap_thread = thread::spawn(move || tap_thread(secs));
    if self_test {
        thread::sleep(Duration::from_millis(500));
        for i in 0..3 {
            post_combo();
            log!("tap: posted test combo {}", i + 1);
            thread::sleep(Duration::from_millis(if slow { 3000 } else { 700 }));
        }
    }
    let _ = tap_thread.join();
    if secure {
        unsafe { DisableSecureEventInput() };
    }
    log!("tap: done; combo hits {}, other key events seen {}", HITS.load(Ordering::Relaxed), OTHER_KEYS.load(Ordering::Relaxed));
}

fn tap_thread(secs: u64) {
    let mask = (1u64 << CGEventType::KeyDown.0) | (1u64 << CGEventType::KeyUp.0) | (1u64 << CGEventType::FlagsChanged.0);
    let t = Instant::now();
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
        log!("tap: CGEventTapCreate returned null (no permission?)");
        return;
    };
    TAP.store(CFRetained::as_ptr(&port).as_ptr(), Ordering::Release);
    let source = CFMachPort::new_run_loop_source(None, Some(&port), 0).expect("run loop source");
    CFRunLoop::current().unwrap().add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
    CGEvent::tap_enable(&port, true);
    log!("tap: created in {:.1} ms; secure input enabled = {}; listening {secs}s",
        t.elapsed().as_secs_f64() * 1000.0, unsafe { IsSecureEventInputEnabled() } != 0);
    CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, secs as f64, false);
    CGEvent::tap_enable(&port, false);
    TAP.store(std::ptr::null_mut(), Ordering::Release);
}

unsafe extern "C-unwind" fn callback(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    _user: *mut c_void,
) -> *mut CGEvent {
    if kind == CGEventType::TapDisabledByTimeout || kind == CGEventType::TapDisabledByUserInput {
        log!("tap: disabled by macOS ({}); re-enabling",
            if kind == CGEventType::TapDisabledByTimeout { "timeout" } else { "user input" });
        if let Some(port) = NonNull::new(TAP.load(Ordering::Acquire)) {
            CGEvent::tap_enable(unsafe { port.as_ref() }, true);
        }
        return event.as_ptr();
    }
    let ev = unsafe { event.as_ref() };
    let code = CGEvent::integer_value_field(Some(ev), CGEventField::KeyboardEventKeycode) as u16;
    let flags = CGEvent::flags(Some(ev));
    if code == KEY_J && flags.contains(hyper()) && kind != CGEventType::FlagsChanged {
        if kind == CGEventType::KeyDown {
            HITS.fetch_add(1, Ordering::Relaxed);
            let sides: Vec<_> = SIDES.iter().filter(|(bit, _)| flags.0 & bit != 0).map(|(_, n)| *n).collect();
            let synthetic = CGEvent::integer_value_field(Some(ev), CGEventField::EventSourceUnixProcessID);
            log!("tap: combo hit, swallowed; modifiers {sides:?}; source pid {synthetic}; secure input {}",
                unsafe { IsSecureEventInputEnabled() } != 0);
            if SLOW.load(Ordering::Relaxed) {
                log!("tap: sleeping 2s inside the callback to provoke a timeout");
                thread::sleep(Duration::from_secs(2));
            }
        }
        return std::ptr::null_mut(); // swallow
    }
    OTHER_KEYS.fetch_add(1, Ordering::Relaxed);
    event.as_ptr()
}

fn post_combo() {
    for down in [true, false] {
        if let Some(e) = CGEvent::new_keyboard_event(None, KEY_J, down) {
            CGEvent::set_flags(Some(&e), hyper());
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&e));
        }
    }
}
