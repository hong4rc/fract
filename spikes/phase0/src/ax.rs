//! Thin helpers over the Accessibility API. Every call here is a synchronous
//! message to another process, so callers must run them off the main thread
//! in the real design.

use std::ptr::NonNull;

use objc2_application_services::{AXError, AXUIElement, AXValue, AXValueType};
use objc2_core_foundation::{CFArray, CFBoolean, CFRetained, CFString, CFType, CGPoint, CGSize};

extern "C-unwind" {
    /// Private, but the only one Fract relies on: maps an AX window to its CGWindowID.
    fn _AXUIElementGetWindow(element: &AXUIElement, id: *mut u32) -> AXError;
}

pub fn app(pid: i32, timeout_secs: f32) -> CFRetained<AXUIElement> {
    let el = unsafe { AXUIElement::new_application(pid) };
    unsafe { el.set_messaging_timeout(timeout_secs) };
    el
}

pub fn attr(el: &AXUIElement, name: &str) -> Result<CFRetained<CFType>, AXError> {
    let mut value: *const CFType = std::ptr::null();
    let err = unsafe { el.copy_attribute_value(&CFString::from_str(name), NonNull::from(&mut value)) };
    if err != AXError::Success {
        return Err(err);
    }
    NonNull::new(value as *mut CFType)
        .map(|p| unsafe { CFRetained::from_raw(p) })
        .ok_or(AXError::NoValue)
}

pub fn windows(app: &AXUIElement) -> Result<Vec<CFRetained<AXUIElement>>, AXError> {
    let array = attr(app, "AXWindows")?.downcast::<CFArray>().map_err(|_| AXError::Failure)?;
    let mut out = Vec::new();
    for i in 0..array.len() {
        let raw = unsafe { array.value_at_index(i as isize) } as *mut AXUIElement;
        if let Some(p) = NonNull::new(raw) {
            out.push(unsafe { CFRetained::retain(p) });
        }
    }
    Ok(out)
}

pub fn window_id(win: &AXUIElement) -> Option<u32> {
    let mut id = 0u32;
    let err = unsafe { _AXUIElementGetWindow(win, &mut id) };
    (err == AXError::Success && id != 0).then_some(id)
}

pub fn string(el: &AXUIElement, name: &str) -> Option<String> {
    attr(el, name).ok()?.downcast::<CFString>().ok().map(|s| s.to_string())
}

pub fn boolean(el: &AXUIElement, name: &str) -> Option<bool> {
    attr(el, name).ok()?.downcast::<CFBoolean>().ok().map(|b| b.as_bool())
}

pub fn position(win: &AXUIElement) -> Option<CGPoint> {
    let value = attr(win, "AXPosition").ok()?.downcast::<AXValue>().ok()?;
    let mut p = CGPoint::new(0.0, 0.0);
    unsafe { value.value(AXValueType::CGPoint, NonNull::from(&mut p).cast()) }.then_some(p)
}

pub fn size(win: &AXUIElement) -> Option<CGSize> {
    let value = attr(win, "AXSize").ok()?.downcast::<AXValue>().ok()?;
    let mut s = CGSize::new(0.0, 0.0);
    unsafe { value.value(AXValueType::CGSize, NonNull::from(&mut s).cast()) }.then_some(s)
}

pub fn set_position(win: &AXUIElement, mut p: CGPoint) -> AXError {
    let Some(value) = (unsafe { AXValue::new(AXValueType::CGPoint, NonNull::from(&mut p).cast()) }) else {
        return AXError::Failure;
    };
    unsafe { win.set_attribute_value(&CFString::from_str("AXPosition"), &value) }
}

pub fn set_size(win: &AXUIElement, mut s: CGSize) -> AXError {
    let Some(value) = (unsafe { AXValue::new(AXValueType::CGSize, NonNull::from(&mut s).cast()) }) else {
        return AXError::Failure;
    };
    unsafe { win.set_attribute_value(&CFString::from_str("AXSize"), &value) }
}

/// AeroSpace's order: size, position, size again, because apps clamp the
/// size differently depending on where the window currently is.
pub fn set_frame(win: &AXUIElement, p: CGPoint, s: CGSize) -> [AXError; 3] {
    [set_size(win, s), set_position(win, p), set_size(win, s)]
}

/// True for windows Fract would consider tiling candidates in a first pass.
pub fn is_standard(win: &AXUIElement) -> bool {
    string(win, "AXSubrole").as_deref() == Some("AXStandardWindow")
}
