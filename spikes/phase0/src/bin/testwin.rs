//! A throwaway app that opens N plain windows, so spikes can move, park,
//! freeze (kill -STOP) and close windows without touching the owner's apps.
//!
//!   testwin [N] [--churn SECS]   (default 3 windows; quit with kill or Ctrl-C)
//!
//! With --churn, every SECS seconds it alternately opens one more window and
//! closes it again, so watchers see real create and destroy events.
//!
//! Each line on standard input takes the first window into macOS fullscreen,
//! or out of it.

use std::io::BufRead;
use std::time::Duration;

use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSWindow, NSWindowStyleMask};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

fn new_window(mtm: MainThreadMarker, i: usize) -> Retained<NSWindow> {
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::Resizable;
    let rect = NSRect::new(NSPoint::new(100.0 + 40.0 * i as f64, 100.0 + 40.0 * i as f64), NSSize::new(480.0, 320.0));
    let w = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(mtm.alloc(), rect, style, NSBackingStoreType::Buffered, false)
    };
    unsafe { w.setReleasedWhenClosed(false) };
    w.setTitle(&NSString::from_str(&format!("fract-testwin {}", i + 1)));
    w.makeKeyAndOrderFront(None);
    w
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let churn: Option<u64> = args.iter().position(|a| a == "--churn").and_then(|i| args.get(i + 1)?.parse().ok());
    let n: usize = std::env::args().nth(1).and_then(|v| v.parse().ok()).unwrap_or(3);
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    let windows: Vec<Retained<NSWindow>> = (0..n).map(|i| new_window(mtm, i)).collect();
    if let Some(secs) = churn {
        std::thread::spawn(move || {
            for round in 0.. {
                std::thread::sleep(Duration::from_secs(secs));
                DispatchQueue::main().exec_async(move || {
                    // SAFETY: the main queue always runs on the main thread.
                    let mtm = unsafe { MainThreadMarker::new_unchecked() };
                    let app = NSApplication::sharedApplication(mtm);
                    if round % 2 == 0 {
                        std::mem::forget(new_window(mtm, n));
                        println!("testwin: opened extra window");
                    } else if let Some(w) = app.windows().iter().find(|w| w.isVisible() && w.title().to_string() == format!("fract-testwin {}", n + 1)) {
                        w.close();
                        println!("testwin: closed extra window");
                    }
                });
            }
        });
    }
    std::thread::spawn(|| {
        for _ in std::io::stdin().lock().lines().map_while(Result::ok) {
            DispatchQueue::main().exec_async(|| {
                // SAFETY: the main queue always runs on the main thread.
                let mtm = unsafe { MainThreadMarker::new_unchecked() };
                let app = NSApplication::sharedApplication(mtm);
                if let Some(w) = app.windows().iter().find(|w| w.title().to_string() == "fract-testwin 1") {
                    w.toggleFullScreen(None);
                }
            });
        }
    });
    println!("testwin pid {} with {} windows", std::process::id(), windows.len());
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    app.run();
}
