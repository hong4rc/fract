//! Thin helpers over the Accessibility API. Every call here is a synchronous
//! message to another process that can take up to the messaging timeout, so
//! they only ever run on that app's own thread (see `app_thread`).

use std::ffi::c_void;
use std::ptr::NonNull;

use fract_core::model::{Rect, WindowInfo};
use fract_core::reactor::ScanError;
use objc2_application_services::{
    AXCopyMultipleAttributeOptions, AXError, AXObserver, AXObserverCallback, AXUIElement, AXValue, AXValueType,
};
use objc2_core_foundation::{
    CFArray, CFBoolean, CFNumber, CFRange, CFRetained, CFString, CFType, CGPoint, CGRect, CGSize,
};
use serde_json::{Map, Value, json};

unsafe extern "C-unwind" {
    /// Private, and the only private symbol Fract uses: maps an Accessibility
    /// window to its window server number (`CGWindowID`).
    fn _AXUIElementGetWindow(element: &AXUIElement, id: *mut u32) -> AXError;
}

/// The Accessibility element of an app, with a per-call timeout. A frozen app
/// costs its own thread at most this long per call.
pub fn app(pid: i32, timeout_secs: f32) -> CFRetained<AXUIElement> {
    let el = unsafe { AXUIElement::new_application(pid) };
    unsafe { el.set_messaging_timeout(timeout_secs) };
    el
}

pub fn observer(pid: i32, callback: AXObserverCallback) -> Result<CFRetained<AXObserver>, AXError> {
    let mut raw: *mut AXObserver = std::ptr::null_mut();
    let err = unsafe { AXObserver::create(pid, callback, NonNull::from(&mut raw)) };
    match NonNull::new(raw) {
        Some(p) if err == AXError::Success => Ok(unsafe { CFRetained::from_raw(p) }),
        _ => Err(err),
    }
}

/// Subscribes `element` to `notification`; already subscribed counts as success.
pub fn subscribe(observer: &AXObserver, element: &AXUIElement, notification: &str) -> bool {
    let err = unsafe { observer.add_notification(element, &CFString::from_str(notification), std::ptr::null_mut()) };
    err == AXError::Success || err == AXError::NotificationAlreadyRegistered
}

pub fn attr(el: &AXUIElement, name: &str) -> Result<CFRetained<CFType>, AXError> {
    let mut value: *const CFType = std::ptr::null();
    let err = unsafe { el.copy_attribute_value(&CFString::from_str(name), NonNull::from(&mut value)) };
    if err != AXError::Success {
        return Err(err);
    }
    NonNull::new(value as *mut CFType).map(|p| unsafe { CFRetained::from_raw(p) }).ok_or(AXError::NoValue)
}

/// The elements of an untyped CFArray.
pub fn items(array: &CFArray) -> Vec<CFRetained<CFType>> {
    (0..array.len())
        .filter_map(|i| {
            let raw = unsafe { array.value_at_index(i as isize) } as *mut CFType;
            NonNull::new(raw).map(|p| unsafe { CFRetained::retain(p) })
        })
        .collect()
}

pub fn windows(app: &AXUIElement) -> Result<Vec<CFRetained<AXUIElement>>, AXError> {
    let array = attr(app, "AXWindows")?.downcast::<CFArray>().map_err(|_| AXError::Failure)?;
    Ok(items(&array).into_iter().filter_map(|v| v.downcast::<AXUIElement>().ok()).collect())
}

/// The window server number, or `None` for windows without one (macOS gives
/// some windows number 0, for example one Finder window).
pub fn window_id(win: &AXUIElement) -> Option<u32> {
    let mut id = 0u32;
    let err = unsafe { _AXUIElementGetWindow(win, &mut id) };
    (err == AXError::Success && id != 0).then_some(id)
}

pub fn focused_window_id(app: &AXUIElement) -> Option<u32> {
    window_id(&*attr(app, "AXFocusedWindow").ok()?.downcast::<AXUIElement>().ok()?)
}

pub fn boolean(el: &AXUIElement, name: &str) -> Option<bool> {
    attr(el, name).ok()?.downcast::<CFBoolean>().ok().map(|b| b.as_bool())
}

fn as_string(v: &CFType) -> Option<String> {
    v.downcast_ref::<CFString>().map(|s| s.to_string())
}

fn as_bool(v: &CFType) -> Option<bool> {
    v.downcast_ref::<CFBoolean>().map(|b| b.as_bool())
}

fn as_point(v: &CFType) -> Option<CGPoint> {
    let mut p = CGPoint::new(0.0, 0.0);
    unsafe { v.downcast_ref::<AXValue>()?.value(AXValueType::CGPoint, NonNull::from(&mut p).cast()) }.then_some(p)
}

fn as_size(v: &CFType) -> Option<CGSize> {
    let mut s = CGSize::new(0.0, 0.0);
    unsafe { v.downcast_ref::<AXValue>()?.value(AXValueType::CGSize, NonNull::from(&mut s).cast()) }.then_some(s)
}

/// Attributes read for every window, in one round trip per window.
const WINDOW_ATTRS: [&str; 12] = [
    "AXRole",
    "AXSubrole",
    "AXTitle",
    "AXPosition",
    "AXSize",
    "AXMinimized",
    "AXFullScreen",
    "AXMain",
    "AXCloseButton",
    "AXFullScreenButton",
    "AXMinimizeButton",
    "AXZoomButton",
];

/// Reads one window. Attributes the window does not have come back empty;
/// the missing ones never fail the whole read.
pub fn read_window(win: &AXUIElement, native_id: u32) -> WindowInfo {
    let names: Vec<CFRetained<CFString>> = WINDOW_ATTRS.iter().map(|n| CFString::from_str(n)).collect();
    let refs: Vec<&CFString> = names.iter().map(|n| &**n).collect();
    let request = CFArray::<CFString>::from_objects(&refs);
    let mut raw: *const CFArray = std::ptr::null();
    let err = unsafe {
        win.copy_multiple_attribute_values(request.as_ref(), AXCopyMultipleAttributeOptions(0), NonNull::from(&mut raw))
    };
    let values = match NonNull::new(raw as *mut CFArray) {
        Some(p) if err == AXError::Success => items(&*unsafe { CFRetained::<CFArray>::from_raw(p) }),
        _ => Vec::new(),
    };
    // Unreadable attributes come back as AXValue errors, which none of the
    // conversions below accept, so they read as missing.
    let get = |i: usize| values.get(i).map(|v| &**v);
    let button = |i: usize| get(i).and_then(|v| v.downcast_ref::<AXUIElement>());
    let frame = match (get(3).and_then(as_point), get(4).and_then(as_size)) {
        (Some(p), Some(s)) => Some(Rect { x: p.x, y: p.y, width: s.width, height: s.height }),
        _ => None,
    };
    WindowInfo {
        native_id,
        role: get(0).and_then(as_string),
        subrole: get(1).and_then(as_string),
        title: get(2).and_then(as_string).unwrap_or_default(),
        frame,
        minimized: get(5).and_then(as_bool).unwrap_or(false),
        fullscreen: get(6).and_then(as_bool).unwrap_or(false),
        main: get(7).and_then(as_bool).unwrap_or(false),
        close_button: button(8).is_some(),
        // A fullscreen button that is present but disabled marks a window that
        // is not meant to be large (AeroSpace's dialog heuristic).
        fullscreen_button: button(9).is_some_and(|b| boolean(b, "AXEnabled") == Some(true)),
        minimize_button: button(10).is_some(),
        zoom_button: button(11).is_some(),
    }
}

fn set(el: &AXUIElement, name: &str, value: &CFType) -> AXError {
    unsafe { el.set_attribute_value(&CFString::from_str(name), value) }
}

pub fn set_bool(el: &AXUIElement, name: &str, value: bool) -> AXError {
    set(el, name, CFBoolean::new(value))
}

pub fn perform(el: &AXUIElement, action: &str) -> AXError {
    unsafe { el.perform_action(&CFString::from_str(action)) }
}

fn set_point(el: &AXUIElement, mut p: CGPoint) -> AXError {
    match unsafe { AXValue::new(AXValueType::CGPoint, NonNull::from(&mut p).cast()) } {
        Some(v) => set(el, "AXPosition", &v),
        None => AXError::Failure,
    }
}

fn set_size(el: &AXUIElement, mut s: CGSize) -> AXError {
    match unsafe { AXValue::new(AXValueType::CGSize, NonNull::from(&mut s).cast()) } {
        Some(v) => set(el, "AXSize", &v),
        None => AXError::Failure,
    }
}

/// Moves and resizes a window. Size, position, then size again, as
/// AeroSpace does: apps limit the size by the screen edge they are near, so
/// the second size write lands once the window is in place. Returns the
/// first error.
pub fn set_frame(win: &AXUIElement, r: Rect) -> AXError {
    let size = CGSize::new(r.width, r.height);
    let errors = [set_size(win, size), set_point(win, CGPoint::new(r.x, r.y)), set_size(win, size)];
    errors.into_iter().find(|e| *e != AXError::Success).unwrap_or(AXError::Success)
}

/// Makes the window its app's main window, raises it, and brings the app to
/// the front, using only Accessibility calls.
pub fn focus(app: &AXUIElement, win: &AXUIElement) -> AXError {
    let main = set_bool(win, "AXMain", true);
    let raise = perform(win, "AXRaise");
    let front = set_bool(app, "AXFrontmost", true);
    [front, raise, main].into_iter().find(|e| *e != AXError::Success).unwrap_or(AXError::Success)
}

/// Brings the window above the others without focusing it or activating
/// its app.
pub fn raise(win: &AXUIElement) -> AXError {
    perform(win, "AXRaise")
}

/// Presses the window's close button, as a click would.
pub fn close(win: &AXUIElement) -> AXError {
    match attr(win, "AXCloseButton").ok().and_then(|b| b.downcast::<AXUIElement>().ok()) {
        Some(button) => perform(&button, "AXPress"),
        None => AXError::NoValue,
    }
}

/// Turns a failed `AXWindows` read into what it means for the app.
pub fn scan_error(err: AXError, pid: i32) -> Option<ScanError> {
    let alive = crate::process_exists(pid);
    match err {
        // The app has no windows attribute at all: treat it as zero windows.
        AXError::AttributeUnsupported | AXError::NoValue | AXError::NotImplemented => None,
        _ if !alive => Some(ScanError::AppGone),
        AXError::CannotComplete => Some(ScanError::Timeout),
        AXError::APIDisabled => Some(ScanError::Other("Accessibility permission is off".into())),
        other => Some(ScanError::Other(format!("reading windows failed: {other:?}"))),
    }
}

/// Every attribute of an element with its value, for bug reports and test
/// fixtures (`fract debug-window`).
pub fn dump(el: &AXUIElement) -> Value {
    let mut raw: *const CFArray = std::ptr::null();
    let err = unsafe { el.copy_attribute_names(NonNull::from(&mut raw)) };
    let names = match NonNull::new(raw as *mut CFArray) {
        Some(p) if err == AXError::Success => items(&*unsafe { CFRetained::<CFArray>::from_raw(p) }),
        _ => return json!({ "error": format!("{err:?}") }),
    };
    let mut out = Map::new();
    for name in names.iter().filter_map(|n| as_string(n)) {
        let value = match attr(el, &name) {
            Ok(v) => render(&v, 0),
            Err(e) => json!({ "error": format!("{e:?}") }),
        };
        out.insert(name, value);
    }
    Value::Object(out)
}

fn render(v: &CFType, depth: usize) -> Value {
    if let Some(s) = as_string(v) {
        return Value::String(s);
    }
    if let Some(b) = as_bool(v) {
        return Value::Bool(b);
    }
    if let Some(n) = v.downcast_ref::<CFNumber>() {
        return n.as_f64().map(Value::from).unwrap_or(Value::Null);
    }
    if let Some(ax) = v.downcast_ref::<AXValue>() {
        return render_ax_value(ax);
    }
    if let Some(el) = v.downcast_ref::<AXUIElement>() {
        if depth > 0 {
            return Value::String("element".into());
        }
        let field = |name| attr(el, name).ok().and_then(|v| as_string(&v));
        return json!({ "role": field("AXRole"), "subrole": field("AXSubrole"), "title": field("AXTitle") });
    }
    if let Some(array) = v.downcast_ref::<CFArray>() {
        let all = items(array);
        if depth > 0 {
            return json!({ "count": all.len() });
        }
        let shown: Vec<Value> = all.iter().take(30).map(|i| render(i, depth + 1)).collect();
        return json!({ "count": all.len(), "items": shown });
    }
    Value::String(format!("{v:?}"))
}

fn render_ax_value(v: &AXValue) -> Value {
    let kind = unsafe { v.r#type() };
    let read = |ptr: NonNull<c_void>| unsafe { v.value(kind, ptr) };
    if kind == AXValueType::CGPoint {
        let mut p = CGPoint::new(0.0, 0.0);
        if read(NonNull::from(&mut p).cast()) {
            return json!({ "x": p.x, "y": p.y });
        }
    } else if kind == AXValueType::CGSize {
        let mut s = CGSize::new(0.0, 0.0);
        if read(NonNull::from(&mut s).cast()) {
            return json!({ "width": s.width, "height": s.height });
        }
    } else if kind == AXValueType::CGRect {
        let mut r = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(0.0, 0.0));
        if read(NonNull::from(&mut r).cast()) {
            return json!({ "x": r.origin.x, "y": r.origin.y, "width": r.size.width, "height": r.size.height });
        }
    } else if kind == AXValueType::CFRange {
        let mut r = CFRange { location: 0, length: 0 };
        if read(NonNull::from(&mut r).cast()) {
            return json!({ "location": r.location, "length": r.length });
        }
    }
    Value::String(format!("AXValue {kind:?}"))
}
