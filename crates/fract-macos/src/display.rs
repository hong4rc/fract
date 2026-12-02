//! The screen Fract tiles on, and the two AppKit notifications that make it
//! look at frames again: the screen changed, and the mouse button went up.
//! Everything here runs on the main thread, inside AppKit's run loop.

use std::ptr::NonNull;

use block2::RcBlock;
use fract_core::model::Rect;
use fract_core::reactor::Input;
use fract_core::tiling::Screen;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSApplicationDidChangeScreenParametersNotification, NSEvent, NSEventMask, NSEventType, NSScreen};
use objc2_foundation::{NSDistributedNotificationCenter, NSNotification, NSNotificationCenter, NSNumber, NSString};

use crate::app_thread::Sink;
use crate::log;

/// The screens, main one (with the menu bar) first, as `Input::Screens`.
/// Frames are in Accessibility coordinates: origin at the top left of the main
/// screen, y growing downwards. AppKit measures from the bottom left of the
/// main screen, so y is flipped.
pub fn screens(mtm: MainThreadMarker) -> Input {
    let screens = NSScreen::screens(mtm);
    let Some(main) = screens.firstObject() else { return Input::Screens(Vec::new()) };
    let height = main.frame().size.height;
    let flip = |r: objc2_foundation::NSRect| Rect {
        x: r.origin.x,
        y: height - (r.origin.y + r.size.height),
        width: r.size.width,
        height: r.size.height,
    };
    let list = screens
        .iter()
        .enumerate()
        .map(|(i, s)| {
            // The display id survives unplugging and plugging back in, so a
            // monitor gets its workspace back.
            let id = s
                .deviceDescription()
                .objectForKey(&NSString::from_str("NSScreenNumber"))
                .and_then(|n| n.downcast::<NSNumber>().ok())
                .map(|n| n.unsignedIntValue())
                .unwrap_or(i as u32);
            Screen { id, name: s.localizedName().to_string(), frame: flip(s.frame()), visible: flip(s.visibleFrame()) }
        })
        .collect();
    Input::Screens(list)
}

/// Moves the mouse pointer to (x, y) unless it is already inside `area`.
pub fn move_mouse(x: f64, y: f64, area: Rect) {
    use objc2_core_graphics::{CGEvent, CGWarpMouseCursorPosition};
    let at = CGEvent::new(None).map(|e| CGEvent::location(Some(&e)));
    if at.is_some_and(|p| p.x >= area.x && p.x < area.right() && p.y >= area.y && p.y < area.bottom()) {
        return;
    }
    let _ = CGWarpMouseCursorPosition(objc2_core_foundation::CGPoint::new(x, y));
}

type Token = Retained<objc2::runtime::ProtocolObject<dyn objc2::runtime::NSObjectProtocol>>;

/// Keeps the observers alive for as long as it is held.
pub struct Observers {
    _screen: Token,
    _lock: [Token; 2],
    _mouse: Option<Retained<AnyObject>>,
}

/// Sends `Input::Display` when screens are added, removed or rearranged, or
/// the Dock or menu bar changes size, `Input::ScreenLocked` when the screen
/// locks or unlocks, and `Input::MouseUp` when the left mouse button is
/// released anywhere. The mouse monitor only observes: it cannot
/// change or swallow clicks.
pub fn observe(sink: Sink, mtm: MainThreadMarker) -> Observers {
    let center = NSNotificationCenter::defaultCenter();
    let screen_sink = sink.clone();
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        let input = screens(mtm);
        log!("screens changed: {input:?}");
        screen_sink(input);
    });
    let screen = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(NSApplicationDidChangeScreenParametersNotification),
            None,
            None,
            &block,
        )
    };
    let distributed = NSDistributedNotificationCenter::defaultCenter();
    let lock = |name: &str, locked: bool| {
        let sink = sink.clone();
        let block = RcBlock::new(move |_: NonNull<NSNotification>| sink(Input::ScreenLocked(locked)));
        unsafe {
            distributed.addObserverForName_object_queue_usingBlock(Some(&NSString::from_str(name)), None, None, &block)
        }
    };
    let lock_tokens = [lock("com.apple.screenIsLocked", true), lock("com.apple.screenIsUnlocked", false)];
    let mouse_block = RcBlock::new(move |event: NonNull<NSEvent>| {
        let down = unsafe { event.as_ref() }.r#type() == NSEventType::LeftMouseDown;
        sink(if down { Input::MouseDown } else { Input::MouseUp });
    });
    let mouse = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(
        NSEventMask::LeftMouseDown | NSEventMask::LeftMouseUp,
        &mouse_block,
    );
    if mouse.is_none() {
        log!("cannot observe mouse-up events; dragged windows snap back only on the next layout change");
    }
    Observers { _screen: screen, _lock: lock_tokens, _mouse: mouse }
}
