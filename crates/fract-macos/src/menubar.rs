//! The menu bar item: the focused workspace's name (and the binding mode
//! when it is not the main one), with a menu to switch workspaces, switch
//! tiling on or off, reload or open the config, and quit.
//!
//! It shows plain text and changes only when the state changes. AeroSpace
//! drew an image for every refresh and leaked about 100 MB of graphics memory
//! per refresh (its issue 2412); text titles avoid that entirely.
//!
//! AppKit objects live on the main thread only: the daemon hands each new
//! state over with `show`, which queues the update on the main queue.

use std::cell::RefCell;
use std::sync::{Arc, OnceLock};

use fract_core::classify::Class;
use fract_core::tiling::{FLOATING_MARK, MenuState, TILED_MARK};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSControlStateValueOff, NSControlStateValueOn, NSMenu, NSMenuItem, NSStatusBar, NSStatusItem,
    NSVariableStatusItemLength,
};
use objc2_foundation::NSString;

/// Where a picked menu item's command goes: a line in the command language,
/// or "open-config" / "quit".
pub type PickSink = Arc<dyn Fn(String) + Send + Sync>;

static PICK: OnceLock<PickSink> = OnceLock::new();

/// A pick that switches to the workspace named after this prefix.
pub const WORKSPACE_PICK: &str = "workspace:";

thread_local! {
    /// The item, on the main thread.
    static ITEM: RefCell<Option<(Retained<NSStatusItem>, Retained<MenuTarget>)>> = const { RefCell::new(None) };
}

define_class!(
    /// Receives menu clicks; each item carries its command as its
    /// represented object.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FractMenuTarget"]
    struct MenuTarget;

    impl MenuTarget {
        #[unsafe(method(pick:))]
        fn pick(&self, sender: &NSMenuItem) {
            let command = sender.representedObject().and_then(|o| o.downcast::<NSString>().ok()).map(|s| s.to_string());
            if let (Some(command), Some(sink)) = (command, PICK.get()) {
                sink(command);
            }
        }
    }
);

impl MenuTarget {
    fn new(mtm: MainThreadMarker) -> Retained<MenuTarget> {
        let this = MenuTarget::alloc(mtm).set_ivars(());
        unsafe { msg_send![super(this), init] }
    }
}

/// Sets where menu picks go. Call once, before the first `show`.
pub fn set_sink(sink: PickSink) {
    let _ = PICK.set(sink);
}

/// Shows this state in the menu bar (`None` removes the item). Safe to call
/// from any thread.
pub fn show(state: Option<MenuState>) {
    dispatch2::DispatchQueue::main().exec_async(move || {
        let Some(mtm) = MainThreadMarker::new() else { return };
        ITEM.with(|cell| {
            let mut slot = cell.borrow_mut();
            match state {
                None => {
                    if let Some((item, _)) = slot.take() {
                        NSStatusBar::systemStatusBar().removeStatusItem(&item);
                    }
                }
                Some(state) => {
                    let (item, target) = slot.get_or_insert_with(|| {
                        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
                        (item, MenuTarget::new(mtm))
                    });
                    update(item, target, &state, mtm);
                }
            }
        });
    });
}

fn entry(menu: &NSMenu, target: &MenuTarget, label: &str, command: &str, checked: bool, mtm: MainThreadMarker) {
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(label),
            Some(sel!(pick:)),
            &NSString::from_str(""),
        )
    };
    unsafe {
        item.setTarget(Some(target));
        item.setRepresentedObject(Some(&NSString::from_str(command) as &AnyObject));
    }
    item.setState(if checked { NSControlStateValueOn } else { NSControlStateValueOff });
    menu.addItem(&item);
}

fn update(item: &NSStatusItem, target: &MenuTarget, state: &MenuState, mtm: MainThreadMarker) {
    if let Some(button) = item.button(mtm) {
        button.setTitle(&NSString::from_str(&state.title()));
    }
    let menu = NSMenu::new(mtm);
    for problem in &state.problems {
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(&format!("⚠ {problem}")),
                None,
                &NSString::from_str(""),
            )
        };
        item.setEnabled(false);
        menu.addItem(&item);
    }
    if !state.problems.is_empty() {
        menu.addItem(&NSMenuItem::separatorItem(mtm));
    }
    if state.enabled {
        // What the mark after the workspace name means, and a way to switch it.
        match state.window {
            Some(Class::Tile) => {
                entry(
                    &menu,
                    target,
                    &format!("{TILED_MARK} Focused window is tiled: float it"),
                    "layout floating",
                    false,
                    mtm,
                );
            }
            Some(Class::Float) => {
                entry(
                    &menu,
                    target,
                    &format!("{FLOATING_MARK} Focused window floats: tile it"),
                    "layout tiling",
                    false,
                    mtm,
                );
            }
            _ => {}
        }
        if state.window.is_some() {
            menu.addItem(&NSMenuItem::separatorItem(mtm));
        }
        for ws in &state.workspaces {
            let label = match ws.windows {
                0 => format!("Workspace {}", ws.name),
                1 => format!("Workspace {}  (1 window)", ws.name),
                n => format!("Workspace {}  ({n} windows)", ws.name),
            };
            // The name travels as data, never parsed as a command line.
            entry(&menu, target, &label, &format!("{WORKSPACE_PICK}{}", ws.name), ws.focused, mtm);
        }
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        entry(&menu, target, "Stop managing windows", "enable off", false, mtm);
    } else {
        entry(&menu, target, "Manage windows", "enable on", false, mtm);
    }
    entry(&menu, target, "Reload config", "reload-config", false, mtm);
    entry(&menu, target, "Open config", "open-config", false, mtm);
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    entry(&menu, target, "Quit Fract", "quit", false, mtm);
    item.setMenu(Some(&menu));
}
