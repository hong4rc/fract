//! Finds other window managers by process name.
//!
//! NSWorkspace does not announce launches or quits of menu bar apps
//! (`LSUIElement`), and AeroSpace is one, so its notifications cannot tell
//! whether AeroSpace runs. The process table can: this asks the kernel for
//! every process name, which takes well under a millisecond.

use std::ffi::CStr;

/// Executable names of window managers that would fight Fract over windows,
/// with the name to show.
const OTHER_MANAGERS: &[(&str, &str)] = &[("AeroSpace", "AeroSpace"), ("Amethyst", "Amethyst"), ("yabai", "yabai")];

/// The first other window manager found running, if any.
pub fn other_window_manager() -> Option<&'static str> {
    let mut pids = vec![0i32; 4096];
    let bytes = (pids.len() * size_of::<i32>()) as i32;
    let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    if count <= 0 {
        return None;
    }
    let own = std::process::id() as i32;
    let mut name = [0u8; 64];
    for &pid in &pids[..(count as usize).min(pids.len())] {
        if pid <= 0 || pid == own {
            continue;
        }
        let len = unsafe { libc::proc_name(pid, name.as_mut_ptr().cast(), name.len() as u32) };
        if len <= 0 {
            continue;
        }
        let Ok(found) = CStr::from_bytes_until_nul(&name).map(|c| c.to_bytes()) else { continue };
        if let Some((_, shown)) = OTHER_MANAGERS.iter().find(|(exe, _)| exe.as_bytes() == found) {
            return Some(shown);
        }
    }
    None
}
