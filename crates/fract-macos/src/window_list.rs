//! The window server's own list of windows. Fract does not manage windows
//! from it; `fract audit` compares it with what Fract tracks, to find ghost
//! windows (tracked but gone) and missed windows (visible but not tracked).
//! Window numbers, owners and bounds need no extra permission.

use fract_core::model::Rect;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{CGWindowListCopyWindowInfo, CGWindowListOption};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};

#[derive(Clone, Debug)]
pub struct ServerWindow {
    pub native_id: u32,
    pub pid: i32,
    /// 0 for normal windows; menus, panels and overlays use higher layers.
    pub layer: i64,
    pub on_screen: bool,
    pub alpha: f64,
    pub bounds: Rect,
}

pub fn list() -> Vec<ServerWindow> {
    let option = CGWindowListOption::OptionAll | CGWindowListOption::ExcludeDesktopElements;
    let Some(array) = CGWindowListCopyWindowInfo(option, 0) else { return Vec::new() };
    // SAFETY: a CFArray of CFDictionary is toll-free bridged to an NSArray of
    // NSDictionary; `array` stays alive for the whole borrow.
    let array: &NSArray<NSDictionary<NSString, AnyObject>> = unsafe { &*CFRetained::as_ptr(&array).as_ptr().cast() };
    array.iter().filter_map(|d| parse(&d)).collect()
}

fn number(d: &NSDictionary<NSString, AnyObject>, key: &str) -> Option<Retained<NSNumber>> {
    d.objectForKey(&NSString::from_str(key))?.downcast::<NSNumber>().ok()
}

fn parse(d: &NSDictionary<NSString, AnyObject>) -> Option<ServerWindow> {
    let bounds = d.objectForKey(&NSString::from_str("kCGWindowBounds"))?.downcast::<NSDictionary>().ok()?;
    // SAFETY: the bounds dictionary maps NSString keys to NSNumber values.
    let bounds: &NSDictionary<NSString, AnyObject> = unsafe { &*(Retained::as_ptr(&bounds).cast()) };
    let edge = |k| number(bounds, k).map(|n| n.doubleValue()).unwrap_or(0.0);
    Some(ServerWindow {
        native_id: number(d, "kCGWindowNumber")?.unsignedIntValue(),
        pid: number(d, "kCGWindowOwnerPID")?.intValue(),
        layer: number(d, "kCGWindowLayer").map(|n| n.longLongValue()).unwrap_or(0),
        on_screen: number(d, "kCGWindowIsOnscreen").is_some_and(|n| n.boolValue()),
        alpha: number(d, "kCGWindowAlpha").map(|n| n.doubleValue()).unwrap_or(1.0),
        bounds: Rect { x: edge("X"), y: edge("Y"), width: edge("Width"), height: edge("Height") },
    })
}
