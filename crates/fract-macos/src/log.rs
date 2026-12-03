//! A plain append-only log: `~/Library/Logs/Fract/fract.log`, also echoed to
//! standard error. Rotated (to `fract.log.old`) when it grows past 5 MB, at
//! startup and while running.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// The open log, its path and how many bytes it holds.
static FILE: Mutex<Option<(File, PathBuf, u64)>> = Mutex::new(None);
const ROTATE_BYTES: u64 = 5 * 1024 * 1024;

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { $crate::log::write(&format!($($arg)*)) };
}

pub fn init(path: &Path) {
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if fs::metadata(path).is_ok_and(|m| m.len() > ROTATE_BYTES) {
        let _ = fs::rename(path, path.with_extension("log.old"));
    }
    *FILE.lock().unwrap_or_else(|e| e.into_inner()) = open(path);
}

fn open(path: &Path) -> Option<(File, PathBuf, u64)> {
    let file = OpenOptions::new().create(true).append(true).open(path).ok()?;
    let size = file.metadata().map(|m| m.len()).unwrap_or(0);
    Some((file, path.to_path_buf(), size))
}

pub fn write(message: &str) {
    let line = format!("{} {message}\n", timestamp());
    eprint!("{line}");
    let mut slot = FILE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((file, path, size)) = slot.as_mut() {
        let _ = file.write_all(line.as_bytes());
        *size += line.len() as u64;
        if *size > ROTATE_BYTES {
            let path = path.clone();
            let _ = fs::rename(&path, path.with_extension("log.old"));
            *slot = open(&path);
        }
    }
}

/// Local time, for example `2026-12-02 16:20:01.123`.
fn timestamp() -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = now.as_secs() as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&secs, &mut tm) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        now.subsec_millis()
    )
}
