//! Apps starting, quitting and coming to the front, from NSWorkspace. These
//! notifications arrive on the main thread, which must be running AppKit's
//! run loop (`NSApplication::run`).

use std::ptr::NonNull;

use block2::RcBlock;
use fract_core::model::{AppInfo, AppPolicy};
use fract_core::reactor::Input;
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_app_kit::{
    NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace, NSWorkspaceApplicationKey,
    NSWorkspaceDidActivateApplicationNotification, NSWorkspaceDidLaunchApplicationNotification,
    NSWorkspaceDidTerminateApplicationNotification,
};
use objc2_foundation::{NSNotification, NSNotificationName};

use crate::app_thread::Sink;

/// What Fract needs to know about a running app. `None` for apps that can
/// never show windows (background-only) and for Fract itself.
pub fn app_info(app: &NSRunningApplication) -> Option<AppInfo> {
    let pid = app.processIdentifier();
    let policy = match app.activationPolicy() {
        NSApplicationActivationPolicy::Regular => AppPolicy::Regular,
        NSApplicationActivationPolicy::Accessory => AppPolicy::Accessory,
        _ => return None,
    };
    if pid <= 0 || pid == std::process::id() as i32 {
        return None;
    }
    Some(AppInfo {
        pid,
        name: app.localizedName().map(|n| n.to_string()).unwrap_or_else(|| format!("pid {pid}")),
        bundle_id: app.bundleIdentifier().map(|b| b.to_string()),
        policy,
    })
}

pub fn running_apps() -> Vec<AppInfo> {
    NSWorkspace::sharedWorkspace().runningApplications().iter().filter_map(|a| app_info(&a)).collect()
}

pub fn frontmost_pid() -> Option<i32> {
    NSWorkspace::sharedWorkspace().frontmostApplication().map(|a| a.processIdentifier())
}

/// Keeps the notification subscriptions alive; dropping it does not remove
/// them, but the daemon holds it for its whole life anyway.
pub struct Observers(#[allow(dead_code)] Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>);

fn running_app(n: &NSNotification) -> Option<Retained<NSRunningApplication>> {
    let info = n.userInfo()?;
    let app = info.objectForKey(unsafe { NSWorkspaceApplicationKey })?;
    app.downcast::<NSRunningApplication>().ok()
}

/// Turns one NSWorkspace notification about an app into reactor inputs.
type Handler = Box<dyn Fn(&NSRunningApplication) -> Vec<Input>>;

/// Forwards app launch, quit and activation to `sink`. Call on the main thread.
pub fn observe(sink: Sink) -> Observers {
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    let subscribe = |name: &NSNotificationName, handle: Handler| {
        let sink = sink.clone();
        let block = RcBlock::new(move |n: NonNull<NSNotification>| {
            if let Some(app) = running_app(unsafe { n.as_ref() }) {
                handle(&app).into_iter().for_each(|input| sink(input));
            }
        });
        unsafe { center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block) }
    };
    Observers(vec![
        subscribe(
            unsafe { NSWorkspaceDidLaunchApplicationNotification },
            Box::new(|app| app_info(app).map(Input::AppLaunched).into_iter().collect()),
        ),
        subscribe(
            unsafe { NSWorkspaceDidTerminateApplicationNotification },
            Box::new(|app| vec![Input::AppTerminated(app.processIdentifier())]),
        ),
        subscribe(
            unsafe { NSWorkspaceDidActivateApplicationNotification },
            Box::new(|app| {
                // Some apps start background-only and become normal apps
                // later, so they were never listed at launch. Listing them
                // again here is harmless: the reactor ignores repeats.
                let mut inputs: Vec<Input> = app_info(app).map(Input::AppLaunched).into_iter().collect();
                inputs.push(Input::AppActivated(app.processIdentifier()));
                inputs
            }),
        ),
    ])
}
