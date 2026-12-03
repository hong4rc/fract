//! Logout, restart and shutdown. macOS asks every app to quit through
//! AppKit, which would otherwise end the process without the daemon bringing
//! parked windows back; the apps would then save (and reopen after the
//! restart) windows sitting in the corner.
//!
//! Two signals lead to the same orderly quit: the power-off announcement,
//! which comes first, and the app delegate's "should terminate" question,
//! answered with "later" so the daemon can finish bringing windows back and
//! exit by itself.

use std::ptr::NonNull;
use std::sync::{Arc, OnceLock};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationDelegate, NSApplicationTerminateReply, NSWorkspace, NSWorkspaceWillPowerOffNotification,
};
use objc2_foundation::NSNotification;

/// Called with the reason when the session asks Fract to quit.
pub type QuitSink = Arc<dyn Fn(String) + Send + Sync>;

static QUIT: OnceLock<QuitSink> = OnceLock::new();

define_class!(
    /// Answers AppKit's quit question.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FractAppDelegate"]
    pub struct AppDelegate;

    unsafe impl NSObjectProtocol for AppDelegate {}

    unsafe impl NSApplicationDelegate for AppDelegate {
        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _sender: &NSApplication) -> NSApplicationTerminateReply {
            if let Some(quit) = QUIT.get() {
                quit("macOS asked Fract to quit (logout, restart or shutdown)".into());
            }
            // The daemon exits by itself once windows are back.
            NSApplicationTerminateReply::TerminateLater
        }
    }
);

/// Keeps the delegate and the observer alive for the daemon's life.
pub struct Session {
    _delegate: Retained<AppDelegate>,
    _observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

/// Routes the session's quit requests to `on_quit`. Call on the main thread
/// before `NSApplication::run`.
pub fn observe(on_quit: QuitSink, mtm: MainThreadMarker) -> Session {
    let _ = QUIT.set(on_quit.clone());
    let delegate: Retained<AppDelegate> = {
        let this = AppDelegate::alloc(mtm).set_ivars(());
        unsafe { msg_send![super(this), init] }
    };
    NSApplication::sharedApplication(mtm).setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        on_quit("the Mac is logging out, restarting or shutting down".into());
    });
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    let observer = unsafe {
        center.addObserverForName_object_queue_usingBlock(Some(NSWorkspaceWillPowerOffNotification), None, None, &block)
    };
    Session { _delegate: delegate, _observer: observer }
}
