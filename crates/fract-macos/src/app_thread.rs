//! One thread per watched app. The thread owns that app's Accessibility
//! elements and observer, runs its own run loop, and sends a full snapshot of
//! the app to the reactor whenever something may have changed.
//!
//! Notifications are only hints: any notification marks the app dirty, and the
//! thread rescans the whole app (1 to 2 ms on this machine). A slow safety
//! rescan catches anything a notification missed. A frozen app only ever
//! blocks its own thread, for at most the messaging timeout per call.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use fract_core::ipc::{error_line, ok_line};
use fract_core::model::{AppInfo, AppSnapshot, Rect};
use fract_core::reactor::{Input, ScanError};
use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication};
use objc2_application_services::{AXObserver, AXUIElement};
use objc2_core_foundation::{
    CFRetained, CFRunLoop, CFRunLoopRunResult, CFRunLoopSource, CFRunLoopSourceContext, CFString, kCFRunLoopDefaultMode,
};
use serde_json::Value;

use crate::{ax, log};

/// Where app threads deliver their results.
pub type Sink = Arc<dyn Fn(Input) + Send + Sync>;

/// A folder holding one empty file per app whose enhanced user interface
/// Fract switched off for a frame write and has not switched back on yet.
/// If Fract dies in between, the next run switches it back on (screen
/// readers and other assistive tools rely on it).
static ENHANCED_OFF: OnceLock<PathBuf> = OnceLock::new();

/// Sets the marker folder. Markers from before the Mac's last start are
/// removed: their process ids may now belong to other apps.
pub fn set_enhanced_marker_dir(dir: PathBuf, boot_time: Option<u64>) {
    let _ = std::fs::create_dir_all(&dir);
    if let (Some(boot), Ok(entries)) = (boot_time, std::fs::read_dir(&dir)) {
        for entry in entries.flatten() {
            let modified = entry.metadata().and_then(|m| m.modified()).ok();
            let secs = modified.and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs());
            if secs.is_none_or(|s| s < boot) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    let _ = ENHANCED_OFF.set(dir);
}

fn enhanced_marker(pid: i32) -> Option<PathBuf> {
    ENHANCED_OFF.get().map(|d| d.join(pid.to_string()))
}

/// How long one Accessibility call to an app may take before it counts as
/// not responding.
const MESSAGING_TIMEOUT_SECS: f32 = 1.0;

const APP_NOTIFICATIONS: &[&str] =
    &["AXWindowCreated", "AXFocusedWindowChanged", "AXMainWindowChanged", "AXApplicationHidden", "AXApplicationShown"];
const WINDOW_NOTIFICATIONS: &[&str] = &[
    "AXUIElementDestroyed",
    "AXWindowMoved",
    "AXWindowResized",
    "AXWindowMiniaturized",
    "AXWindowDeminiaturized",
    "AXTitleChanged",
];

pub enum Command {
    /// Scan now and report the result even if it is the same as the last one:
    /// the reactor may not have believed that one (screen locked, a change of
    /// Space).
    Rescan,
    /// Move and resize windows: (native id, frame). With `issued`, the time
    /// the request reached the daemon, the write time is logged.
    SetFrames {
        frames: Vec<(u32, Rect)>,
        issued: Option<Instant>,
        /// Told when the writes are done (used when quitting).
        done: Option<Sender<bool>>,
    },
    Focus(u32),
    /// Bring a window above the others without focusing it.
    Raise(u32),
    Close(u32),
    /// Set a true-or-false attribute of a window (AXFullScreen, AXMinimized).
    SetFlag {
        native_id: u32,
        attribute: String,
        value: bool,
    },
    /// Dump every attribute of one window, merge it into `extra` under
    /// `attributes`, and send the reply line.
    Dump {
        native_id: u32,
        extra: Value,
        reply: Sender<String>,
    },
    Stop,
}

/// Wakes an app thread from other threads: a run-loop source on the
/// thread's run loop. A signalled source stays signalled until the run loop
/// handles it, so a command sent while the thread is busy (scanning, say)
/// still ends its next wait at once. CFRunLoopStop alone was lost in that
/// case, and the command waited for the next safety rescan, 5 seconds later.
struct Waker {
    run_loop: CFRetained<CFRunLoop>,
    source: CFRetained<CFRunLoopSource>,
}
// SAFETY: CFRunLoopSourceSignal and CFRunLoopWakeUp are documented as safe to
// call from any thread; nothing else is called through this handle.
unsafe impl Send for Waker {}
unsafe impl Sync for Waker {}

/// The source's work: none. The thread reads its commands once the run loop
/// returns.
unsafe extern "C-unwind" fn on_wake(_info: *mut c_void) {}

impl Waker {
    /// Adds a waking source to the current thread's run loop.
    fn install() -> Waker {
        let mut context = CFRunLoopSourceContext {
            version: 0,
            info: std::ptr::null_mut(),
            retain: None,
            release: None,
            copyDescription: None,
            equal: None,
            hash: None,
            schedule: None,
            cancel: None,
            perform: Some(on_wake),
        };
        // SAFETY: the context is valid for the call, and CoreFoundation
        // copies it.
        let source = unsafe { CFRunLoopSource::new(None, 0, &mut context) }.expect("create a run-loop source");
        let run_loop = CFRunLoop::current().expect("every thread has a run loop");
        run_loop.add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
        Waker { run_loop, source }
    }

    fn wake(&self) {
        self.source.signal();
        self.run_loop.wake_up();
    }
}

pub struct AppThread {
    tx: Sender<Command>,
    waker: Waker,
}

impl AppThread {
    pub fn spawn(info: AppInfo, sink: Sink, safety_rescan: Duration) -> AppThread {
        let (tx, rx) = mpsc::channel();
        let (loop_tx, loop_rx) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name(format!("app {} {}", info.pid, info.name))
            .spawn(move || {
                let waker = Waker::install();
                let _ = loop_tx.send(Waker { run_loop: waker.run_loop.clone(), source: waker.source.clone() });
                watch(info, sink, rx, safety_rescan);
            })
            .expect("spawn app thread");
        let waker = loop_rx.recv().expect("app thread reports its run loop");
        AppThread { tx, waker }
    }

    /// Queues a command and wakes the thread. False when the thread is gone.
    pub fn send(&self, command: Command) -> bool {
        let sent = self.tx.send(command).is_ok();
        // Makes the thread's current (or next) run-loop wait return at once.
        self.waker.wake();
        sent
    }
}

thread_local! {
    /// Set by the observer callback, cleared by the scan it triggers.
    static DIRTY: Cell<bool> = const { Cell::new(false) };
}

unsafe extern "C-unwind" fn on_notification(
    _observer: NonNull<AXObserver>,
    _element: NonNull<AXUIElement>,
    _notification: NonNull<CFString>,
    _refcon: *mut c_void,
) {
    DIRTY.set(true);
}

struct Watcher {
    pid: i32,
    name: String,
    app: CFRetained<AXUIElement>,
    observer: CFRetained<AXObserver>,
    sink: Sink,
    app_subscribed: bool,
    /// The app's windows from the last scan, by native id.
    elements: HashMap<u32, CFRetained<AXUIElement>>,
    subscribed: HashSet<u32>,
    last_sent: Option<AppSnapshot>,
    /// Windows whose last move failed and was logged; the same failure is
    /// not logged again on every retry.
    failed: HashSet<u32>,
}

fn watch(info: AppInfo, sink: Sink, rx: Receiver<Command>, safety_rescan: Duration) {
    let pid = info.pid;
    let observer = match ax::observer(pid, Some(on_notification)) {
        Ok(o) => o,
        Err(e) => {
            sink(Input::Snapshot { pid, result: Err(ScanError::Other(format!("cannot observe the app: {e:?}"))) });
            return;
        }
    };
    let source = unsafe { observer.run_loop_source() };
    let run_loop = CFRunLoop::current().expect("every thread has a run loop");
    let mode = unsafe { kCFRunLoopDefaultMode };
    run_loop.add_source(Some(&source), mode);

    let mut w = Watcher {
        pid,
        name: info.name,
        app: ax::app(pid, MESSAGING_TIMEOUT_SECS),
        observer,
        sink,
        app_subscribed: false,
        elements: HashMap::new(),
        subscribed: HashSet::new(),
        last_sent: None,
        failed: HashSet::new(),
    };
    // A previous run died while this app's enhanced interface was off.
    if let Some(marker) = enhanced_marker(pid)
        && marker.exists()
    {
        ax::set_bool(&w.app, "AXEnhancedUserInterface", true);
        let _ = std::fs::remove_file(marker);
    }
    if !w.scan() {
        return;
    }
    let mut next_safety = Instant::now() + safety_rescan;
    loop {
        let wait = next_safety.saturating_duration_since(Instant::now()).as_secs_f64();
        CFRunLoop::run_in_mode(mode, wait, true);
        // Handle everything already queued, so a burst of notifications
        // becomes one scan.
        while CFRunLoop::run_in_mode(mode, 0.0, true) == CFRunLoopRunResult::HandledSource {}
        let mut rescan = DIRTY.replace(false) || Instant::now() >= next_safety;
        loop {
            match rx.try_recv() {
                Ok(Command::Rescan) => {
                    w.last_sent = None;
                    rescan = true;
                }
                Ok(Command::SetFrames { frames, issued, done }) => {
                    if !w.know(frames.iter().map(|(id, _)| *id)) {
                        return;
                    }
                    let ok = w.set_frames(&frames, issued);
                    if let Some(done) = done {
                        let _ = done.send(ok);
                    }
                    rescan = true;
                }
                Ok(Command::Focus(native_id)) => {
                    if !w.know([native_id]) {
                        return;
                    }
                    w.focus(native_id);
                }
                Ok(Command::Raise(native_id)) => {
                    if !w.know([native_id]) {
                        return;
                    }
                    if let Some(win) = w.elements.get(&native_id) {
                        let err = ax::raise(win);
                        if err != objc2_application_services::AXError::Success {
                            log!("{} ({}): raising window {native_id}: {err:?}", w.name, w.pid);
                        }
                    }
                }
                Ok(Command::SetFlag { native_id, attribute, value }) => {
                    if let Some(win) = w.elements.get(&native_id) {
                        let err = ax::set_bool(win, &attribute, value);
                        if err != objc2_application_services::AXError::Success {
                            log!("{} ({}): setting {attribute} on window {native_id}: {err:?}", w.name, w.pid);
                        }
                    }
                    rescan = true;
                }
                Ok(Command::Close(native_id)) => {
                    w.close(native_id);
                    rescan = true;
                }
                Ok(Command::Dump { native_id, extra, reply }) => w.dump(native_id, extra, reply),
                Ok(Command::Stop) | Err(TryRecvError::Disconnected) => return,
                Err(TryRecvError::Empty) => break,
            }
        }
        if rescan {
            if !w.scan() {
                return;
            }
            next_safety = Instant::now() + safety_rescan;
        }
    }
}

impl Watcher {
    /// Makes sure the windows a command names are known, scanning again if
    /// one is not. The last scan can miss windows that exist: while the
    /// screen is locked macOS lists none, and a move asked for right after
    /// unlocking would otherwise be dropped. Returns false when the app is
    /// gone.
    fn know(&mut self, ids: impl IntoIterator<Item = u32>) -> bool {
        if ids.into_iter().all(|id| self.elements.contains_key(&id)) {
            return true;
        }
        self.scan()
    }

    /// Scans the app and reports the result if it differs from the last one.
    /// Returns false when the app is gone and the thread should end.
    fn scan(&mut self) -> bool {
        if !self.app_subscribed {
            // Can fail while an app is still launching; retried on every scan.
            self.app_subscribed = APP_NOTIFICATIONS.iter().all(|n| ax::subscribe(&self.observer, &self.app, n));
        }
        let start = Instant::now();
        let result = self.read();
        let took = start.elapsed();
        if took > Duration::from_millis(100) {
            log!("{} ({}): scan took {} ms", self.name, self.pid, took.as_millis());
        }
        let gone = result == Err(ScanError::AppGone);
        match &result {
            Ok(snapshot) if self.last_sent.as_ref() == Some(snapshot) => return true,
            Ok(snapshot) => self.last_sent = Some(snapshot.clone()),
            Err(_) => self.last_sent = None,
        }
        (self.sink)(Input::Snapshot { pid: self.pid, result });
        !gone
    }

    fn read(&mut self) -> Result<AppSnapshot, ScanError> {
        let list = match ax::windows(&self.app) {
            Ok(list) => list,
            Err(e) => match ax::scan_error(e, self.pid) {
                Some(err) => return Err(err),
                None => Vec::new(),
            },
        };
        let mut snapshot = AppSnapshot::default();
        let mut elements = HashMap::new();
        for win in list {
            let Some(id) = ax::window_id(&win) else {
                snapshot.without_id += 1;
                continue;
            };
            if !self.subscribed.contains(&id)
                && WINDOW_NOTIFICATIONS.iter().all(|n| ax::subscribe(&self.observer, &win, n))
            {
                self.subscribed.insert(id);
            }
            snapshot.windows.push(ax::read_window(&win, id));
            elements.insert(id, win);
        }
        self.subscribed.retain(|id| elements.contains_key(id));
        self.elements = elements;
        snapshot.focused = ax::focused_window_id(&self.app);
        snapshot.hidden = ax::boolean(&self.app, "AXHidden").unwrap_or(false);
        Ok(snapshot)
    }

    /// Writes the frames; true when every write succeeded.
    fn set_frames(&mut self, frames: &[(u32, Rect)], issued: Option<Instant>) -> bool {
        let start = Instant::now();
        let mut all_ok = true;
        // Apps with "enhanced user interface" on (switched on by assistive
        // tools, Chrome and Electron among them) animate every move. Turn it
        // off while writing, then restore it.
        let enhanced = ax::boolean(&self.app, "AXEnhancedUserInterface") == Some(true);
        let marker = enhanced.then(|| enhanced_marker(self.pid)).flatten();
        if enhanced {
            if let Some(m) = &marker {
                let _ = std::fs::File::create(m);
            }
            ax::set_bool(&self.app, "AXEnhancedUserInterface", false);
        }
        for (native_id, frame) in frames {
            match self.elements.get(native_id) {
                Some(win) => {
                    let err = ax::set_frame(win, *frame);
                    if err == objc2_application_services::AXError::Success {
                        self.failed.remove(native_id);
                    } else {
                        all_ok = false;
                        if self.failed.insert(*native_id) {
                            log!("{} ({}): moving window {native_id} failed: {err:?}", self.name, self.pid);
                        }
                    }
                }
                None => {
                    all_ok = false;
                    log!("{} ({}): window {native_id} to move is gone", self.name, self.pid);
                }
            }
        }
        if enhanced {
            ax::set_bool(&self.app, "AXEnhancedUserInterface", true);
            if let Some(m) = &marker {
                let _ = std::fs::remove_file(m);
            }
        }
        if let Some(issued) = issued {
            log!(
                "timing: {} ({}): {} frames written in {:.2} ms; {:.2} ms after the request",
                self.name,
                self.pid,
                frames.len(),
                start.elapsed().as_secs_f64() * 1000.0,
                issued.elapsed().as_secs_f64() * 1000.0
            );
        }
        all_ok
    }

    fn focus(&self, native_id: u32) {
        match self.elements.get(&native_id) {
            Some(win) => {
                let err = ax::focus(&self.app, win);
                if err != objc2_application_services::AXError::Success {
                    log!("{} ({}): focusing window {native_id}: {err:?}", self.name, self.pid);
                }
                // AeroSpace also activates the app through AppKit; between the
                // two, the app comes to the front on every macOS version.
                // NSRunningApplication is documented as safe on any thread.
                if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(self.pid) {
                    app.activateWithOptions(NSApplicationActivationOptions::empty());
                }
            }
            None => log!("{} ({}): window {native_id} to focus is gone", self.name, self.pid),
        }
    }

    fn close(&self, native_id: u32) {
        if let Some(win) = self.elements.get(&native_id) {
            let err = ax::close(win);
            if err != objc2_application_services::AXError::Success {
                log!("{} ({}): closing window {native_id}: {err:?}", self.name, self.pid);
            }
        }
    }

    fn dump(&self, native_id: u32, mut extra: Value, reply: Sender<String>) {
        let line = match self.elements.get(&native_id) {
            Some(el) => {
                extra["attributes"] = ax::dump(el);
                ok_line(extra)
            }
            None => error_line("the window was not in the app's last scan"),
        };
        let _ = reply.send(line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs one run-loop wait of up to 3 seconds on a new thread, after the
    /// wake-up was already sent while the thread was busy, and returns how
    /// long the wait took.
    fn wait_after_early_wake(wake: impl FnOnce(&Waker)) -> Duration {
        let (tx, rx) = mpsc::sync_channel(1);
        let (go_tx, go_rx) = mpsc::sync_channel::<()>(1);
        let worker = thread::spawn(move || {
            let waker = Waker::install();
            tx.send(Waker { run_loop: waker.run_loop.clone(), source: waker.source.clone() }).unwrap();
            go_rx.recv().unwrap(); // busy until the wake-up was sent
            let start = Instant::now();
            CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, 3.0, true);
            start.elapsed()
        });
        let waker = rx.recv().unwrap();
        wake(&waker);
        go_tx.send(()).unwrap();
        worker.join().unwrap()
    }

    #[test]
    fn a_wake_sent_while_the_thread_is_busy_is_not_lost() {
        let took = wait_after_early_wake(Waker::wake);
        assert!(took < Duration::from_millis(500), "the wait took {took:?}");
    }

    #[test]
    fn stop_and_wake_up_alone_are_lost_while_the_thread_is_busy() {
        // The old way: the wait ran to its end, as the 5-second delay seen
        // when Edge closed a window.
        let took = wait_after_early_wake(|w| {
            w.run_loop.stop();
            w.run_loop.wake_up();
        });
        assert!(took >= Duration::from_secs(2), "the wait took {took:?}");
    }
}
