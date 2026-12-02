//! Where Fract keeps its files.

use std::path::PathBuf;

fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/tmp".into()))
}

/// The control socket. `FRACT_SOCKET` overrides it (for tests and a second
/// daemon during development).
pub fn socket() -> PathBuf {
    std::env::var_os("FRACT_SOCKET")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join("Library/Application Support/Fract/fract.sock"))
}

pub fn log() -> PathBuf {
    home().join("Library/Logs/Fract/fract.log")
}
