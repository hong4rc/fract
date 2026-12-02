//! Every call Fract makes into macOS lives in this crate, so the unsafe code
//! is in one place and the rest of Fract works with plain data.
//!
//! - [`ax`]: the Accessibility API (read windows, dump attributes).
//! - [`app_thread`]: one thread per app that watches it and reports snapshots.
//! - [`workspace`]: app launch, quit and activation from NSWorkspace.
//! - [`window_list`]: the window server's own list, used to audit Fract.
//! - [`log`]: the daemon log.

pub mod app_thread;
pub mod ax;
pub mod log;
pub mod window_list;
pub mod workspace;

/// True when the user has switched Fract on in the Accessibility settings.
pub fn is_trusted() -> bool {
    unsafe { objc2_application_services::AXIsProcessTrusted() }
}

/// True when a process with this id exists (it may belong to anyone).
pub fn process_exists(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 || *libc::__error() == libc::EPERM }
}
