//! The daemon: wires macOS events, app threads, the reactor and the socket.
//!
//! Threads:
//! - main: AppKit's run loop, only so NSWorkspace can deliver app launch,
//!   quit and activation notifications.
//! - reactor: owns the model. Everything reaches it through one channel, and
//!   it never waits on another process.
//! - one per watched app: Accessibility reads for that app only.
//! - socket: accepts clients; one short-lived thread per client.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use fract_core::classify::Rules;
use fract_core::ipc::{Request, error_line, event_line, ok_line};
use fract_core::model::WindowId;
use fract_core::reactor::{Effect, Input, Reactor};
use fract_macos::app_thread::{AppThread, Command, Sink};
use fract_macos::{log, workspace};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

use crate::{paths, server};

/// How often every app is rescanned even without notifications, to catch any
/// change a notification missed. Measured cost: about 0.2% of one core with a
/// one-second interval over 13 apps, so five seconds is negligible.
const SAFETY_RESCAN: Duration = Duration::from_secs(5);

/// Everything the reactor thread receives.
pub enum Msg {
    Input(Input),
    /// A client request; the reply line goes to the sender. For `subscribe`,
    /// the sender stays registered and receives every event line.
    Request(Request, Sender<String>),
}

pub fn run() -> i32 {
    fract_macos::log::init(&paths::log());
    log!("fract {} daemon starting (pid {})", env!("CARGO_PKG_VERSION"), std::process::id());
    let Some(mtm) = MainThreadMarker::new() else {
        log!("the daemon must run on the main thread");
        return 1;
    };
    wait_for_trust();

    let socket = paths::socket();
    let listener = match server::bind(&socket) {
        Ok(l) => l,
        Err(e) => {
            log!("cannot open the control socket {}: {e}", socket.display());
            return 1;
        }
    };
    log!("listening on {}", socket.display());

    let (tx, rx) = mpsc::channel::<Msg>();
    let sink: Sink = {
        let tx = tx.clone();
        Arc::new(move |input| {
            let _ = tx.send(Msg::Input(input));
        })
    };
    // Subscribe before listing, so an app that starts in between is not lost;
    // the reactor ignores the duplicate.
    let _observers = workspace::observe(sink.clone());
    for app in workspace::running_apps() {
        sink(Input::AppLaunched(app));
    }
    if let Some(pid) = workspace::frontmost_pid() {
        sink(Input::AppActivated(pid));
    }
    server::serve(listener, tx);
    let reactor_sink = sink.clone();
    thread::Builder::new()
        .name("reactor".into())
        .spawn(move || reactor_loop(rx, reactor_sink))
        .expect("spawn reactor thread");

    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    app.run();
    0
}

/// Waits until the user switches Fract on in the Accessibility settings.
/// Never shows a prompt itself.
fn wait_for_trust() {
    if fract_macos::is_trusted() {
        return;
    }
    log!(
        "waiting for the Accessibility permission: System Settings > Privacy & Security > Accessibility \
         (named \"Device Control and Data Access\" on some macOS 27 versions); switch on Fract"
    );
    while !fract_macos::is_trusted() {
        thread::sleep(Duration::from_secs(2));
    }
    log!("Accessibility permission granted");
}

fn reactor_loop(rx: Receiver<Msg>, sink: Sink) {
    let mut reactor = Reactor::new(Rules::builtin());
    let mut threads: HashMap<i32, AppThread> = HashMap::new();
    let mut subscribers: Vec<Sender<String>> = Vec::new();
    for msg in rx {
        match msg {
            Msg::Input(input) => {
                for effect in reactor.handle(input) {
                    match effect {
                        Effect::StartApp(info) => {
                            let pid = info.pid;
                            threads.insert(pid, AppThread::spawn(info, sink.clone(), SAFETY_RESCAN));
                        }
                        Effect::StopApp(pid) => {
                            if let Some(t) = threads.remove(&pid) {
                                t.send(Command::Stop);
                            }
                        }
                        Effect::Publish(event) => {
                            let line = event_line(&event);
                            subscribers.retain(|s| s.send(line.clone()).is_ok());
                        }
                        Effect::Log(message) => log!("{message}"),
                    }
                }
            }
            Msg::Request(Request::Subscribe, reply) => {
                if reply.send(ok_line(reactor.model.tree())).is_ok() {
                    subscribers.push(reply);
                }
            }
            Msg::Request(Request::DebugWindow { window_id }, reply) => {
                let Some(window) = reactor.model.windows.get(&WindowId(window_id)) else {
                    let _ = reply.send(error_line(&format!("no window with id {window_id}; see fract list-windows")));
                    continue;
                };
                let app = reactor.model.apps.get(&window.pid);
                let extra = serde_json::json!({
                    "window": reactor.model.window_view(window),
                    "app": app.map(|a| reactor.model.app_view(a)),
                    "app-focused": app.is_some_and(|a| a.focused == Some(window.info.native_id)),
                    "settled": window.settled,
                    "read": window.info,
                });
                let command = Command::Dump { native_id: window.info.native_id, extra, reply: reply.clone() };
                if !threads.get(&window.pid).is_some_and(|t| t.send(command)) {
                    let _ = reply.send(error_line("the app's thread is not running"));
                }
            }
            Msg::Request(request, reply) => {
                let line = reactor.answer(&request).unwrap_or_else(|| error_line("unsupported request"));
                let _ = reply.send(line);
            }
        }
    }
}
