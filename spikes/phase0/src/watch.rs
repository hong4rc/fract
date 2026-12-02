//! Spike: one thread per app, each with its own run loop and AXObserver.
//! Each thread also rescans its own app every `rescan` seconds and reports how
//! long that took. Freezing one app (kill -STOP) must not slow the others.

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::thread;
use std::time::{Duration, Instant};

use objc2_app_kit::{NSApplicationActivationPolicy, NSWorkspace};
use objc2_application_services::{AXError, AXObserver, AXUIElement};
use objc2_core_foundation::{kCFRunLoopDefaultMode, CFRetained, CFRunLoop, CFString};

use crate::{ax, log};

const APP_NOTIFICATIONS: &[&str] = &["AXWindowCreated", "AXFocusedWindowChanged", "AXMainWindowChanged"];
const WINDOW_NOTIFICATIONS: &[&str] =
    &["AXUIElementDestroyed", "AXWindowMoved", "AXWindowResized", "AXWindowMiniaturized", "AXWindowDeminiaturized"];

struct AppThread {
    pid: i32,
    name: String,
    observer: CFRetained<AXObserver>,
}

thread_local! {
    static CURRENT: RefCell<Option<AppThread>> = const { RefCell::new(None) };
}

pub fn run(secs: u64, rescan: f64, only: Option<&str>) {
    let apps: Vec<(i32, String)> = {
        NSWorkspace::sharedWorkspace()
            .runningApplications()
            .iter()
            .filter(|a| a.activationPolicy() == NSApplicationActivationPolicy::Regular)
            .map(|a| (a.processIdentifier(), a.localizedName().map(|n| n.to_string()).unwrap_or_default()))
            .filter(|(pid, name)| *pid != std::process::id() as i32 && only.is_none_or(|o| name.contains(o)))
            .collect()
    };
    log!("watch: {} regular apps, {}s, rescan every {}s", apps.len(), secs, rescan);
    let deadline = Instant::now() + Duration::from_secs(secs);
    let handles: Vec<_> = apps
        .into_iter()
        .map(|(pid, name)| thread::spawn(move || app_thread(pid, name, deadline, rescan)))
        .collect();
    for h in handles {
        let _ = h.join();
    }
}

fn app_thread(pid: i32, name: String, deadline: Instant, rescan: f64) {
    let app = ax::app(pid, 1.0);
    let mut raw: *mut AXObserver = std::ptr::null_mut();
    let err = unsafe { AXObserver::create(pid, Some(callback), NonNull::from(&mut raw)) };
    let Some(observer) = NonNull::new(raw).filter(|_| err == AXError::Success) else {
        log!("{name}({pid}): observer create failed {err:?}");
        return;
    };
    let observer = unsafe { CFRetained::from_raw(observer) };
    let source = unsafe { observer.run_loop_source() };
    CFRunLoop::current().unwrap().add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
    for n in APP_NOTIFICATIONS {
        unsafe { observer.add_notification(&app, &CFString::from_str(n), std::ptr::null_mut()) };
    }
    CURRENT.with(|c| *c.borrow_mut() = Some(AppThread { pid, name: name.clone(), observer }));

    scan(&app, &name, pid, true);
    while Instant::now() < deadline {
        let left = deadline.saturating_duration_since(Instant::now()).as_secs_f64();
        CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, rescan.min(left), false);
        if Instant::now() < deadline {
            scan(&app, &name, pid, false);
        }
    }
}

/// Enumerate the app's windows, subscribe to each one, and report timing.
fn scan(app: &AXUIElement, name: &str, pid: i32, first: bool) {
    let start = Instant::now();
    let result = ax::windows(app);
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    match result {
        Ok(wins) => {
            let ids: Vec<_> = wins.iter().map(|w| ax::window_id(w).unwrap_or(0)).collect();
            for w in &wins {
                subscribe_window(w);
            }
            if first || ms > 50.0 {
                log!("{name}({pid}): scan {} windows in {ms:.1} ms ids={ids:?}", wins.len());
            }
        }
        Err(e) => log!("{name}({pid}): scan failed {e:?} after {ms:.1} ms"),
    }
}

fn subscribe_window(win: &AXUIElement) {
    let id = ax::window_id(win).unwrap_or(0) as usize;
    CURRENT.with(|c| {
        if let Some(t) = c.borrow().as_ref() {
            for n in WINDOW_NOTIFICATIONS {
                // Re-adding an existing subscription returns NotificationAlreadyRegistered; harmless.
                unsafe { t.observer.add_notification(win, &CFString::from_str(n), id as *mut c_void) };
            }
        }
    });
}

unsafe extern "C-unwind" fn callback(
    _observer: NonNull<AXObserver>,
    element: NonNull<AXUIElement>,
    notification: NonNull<CFString>,
    refcon: *mut c_void,
) {
    let element = unsafe { element.as_ref() };
    let notification = unsafe { notification.as_ref() }.to_string();
    let id = ax::window_id(element).unwrap_or(refcon as usize as u32);
    let (pid, name) = CURRENT.with(|c| c.borrow().as_ref().map(|t| (t.pid, t.name.clone())).unwrap_or_default());
    log!("{name}({pid}): {notification} window={id}");
    if notification == "AXWindowCreated" {
        subscribe_window(element);
    }
}
