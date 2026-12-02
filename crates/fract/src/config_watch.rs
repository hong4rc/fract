//! Reloads the config file when it changes, without polling: a kqueue watch
//! on the file and its folder (editors often replace a file instead of
//! writing it, which only the folder sees). When neither exists yet, the
//! nearest existing parent folder is watched, so creating the file works too.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use fract_macos::log;

/// Waits this long after a change before reading, so an editor that writes
/// in several steps is read once, finished.
const SETTLE: Duration = Duration::from_millis(150);

pub fn spawn(path: PathBuf, changed: impl Fn() + Send + 'static) {
    let spawned = thread::Builder::new().name("config watch".into()).spawn(move || {
        loop {
            if let Err(e) = wait_for_change(&path) {
                log!("cannot watch {} for changes: {e}; use fract reload-config", path.display());
                return;
            }
            thread::sleep(SETTLE);
            changed();
        }
    });
    if let Err(e) = spawned {
        log!("cannot start the config watcher: {e}");
    }
}

/// The file, its folder, or the nearest folder above that exists.
fn watch_targets(path: &Path) -> Vec<PathBuf> {
    let mut targets: Vec<PathBuf> = Vec::new();
    if path.exists() {
        targets.push(path.to_path_buf());
    }
    let mut dir = path.parent();
    while let Some(d) = dir {
        if d.is_dir() {
            targets.push(d.to_path_buf());
            break;
        }
        dir = d.parent();
    }
    targets
}

/// Blocks until something under the watch targets changes.
fn wait_for_change(path: &Path) -> std::io::Result<()> {
    let kq = unsafe { libc::kqueue() };
    if kq < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut fds = Vec::new();
    let mut changes = Vec::new();
    for target in watch_targets(path) {
        let Ok(c_path) = CString::new(target.as_os_str().as_bytes()) else { continue };
        let fd = unsafe { libc::open(c_path.as_ptr(), libc::O_EVTONLY) };
        if fd < 0 {
            continue;
        }
        fds.push(fd);
        changes.push(libc::kevent {
            ident: fd as usize,
            filter: libc::EVFILT_VNODE,
            flags: libc::EV_ADD | libc::EV_CLEAR,
            fflags: libc::NOTE_WRITE | libc::NOTE_DELETE | libc::NOTE_RENAME | libc::NOTE_EXTEND | libc::NOTE_ATTRIB,
            data: 0,
            udata: std::ptr::null_mut(),
        });
    }
    let result = if changes.is_empty() {
        Err(std::io::Error::other("nothing to watch"))
    } else {
        let mut event: libc::kevent = unsafe { std::mem::zeroed() };
        let mut changelist = changes.as_ptr();
        let mut nchanges = changes.len() as i32;
        loop {
            let n = unsafe { libc::kevent(kq, changelist, nchanges, &mut event, 1, std::ptr::null()) };
            if n >= 0 {
                break Ok(());
            }
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::Interrupted {
                break Err(err);
            }
            // Interrupted by a signal: the watches are registered; wait again.
            changelist = std::ptr::null();
            nchanges = 0;
        }
    };
    for fd in fds {
        unsafe { libc::close(fd) };
    }
    unsafe { libc::close(kq) };
    result
}
