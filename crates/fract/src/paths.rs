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

/// The user's config file: `FRACT_CONFIG`, else
/// `$XDG_CONFIG_HOME/fract/fract.toml`, else `~/.config/fract/fract.toml`.
pub fn config() -> PathBuf {
    if let Some(path) = std::env::var_os("FRACT_CONFIG") {
        return PathBuf::from(path);
    }
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".config"));
    base.join("fract/fract.toml")
}

/// The state file: workspaces and parked windows, so a crash loses nothing.
/// `FRACT_STATE` overrides it; a daemon on another socket (`FRACT_SOCKET`)
/// keeps its own next to that socket, so it never touches the real one.
pub fn state() -> PathBuf {
    if let Some(path) = std::env::var_os("FRACT_STATE") {
        return PathBuf::from(path);
    }
    match std::env::var_os("FRACT_SOCKET") {
        Some(socket) => PathBuf::from(socket).with_extension("state.json"),
        None => home().join("Library/Application Support/Fract/state.json"),
    }
}

/// The hints file: each window's workspace by app and title hash, kept
/// across restarts of the Mac. Next to the state file.
pub fn hints() -> PathBuf {
    state().with_file_name(match std::env::var_os("FRACT_SOCKET") {
        Some(_) => "hints-test.json",
        None => "hints.json",
    })
}

/// One file per app whose enhanced user interface is switched off during a
/// frame write. Next to the state file.
pub fn enhanced_markers() -> PathBuf {
    state().with_file_name("enhanced-off")
}

/// The launchd agent that starts Fract at login and restarts it after a crash.
pub fn launch_agent() -> PathBuf {
    home().join("Library/LaunchAgents/dev.fract.Fract.plist")
}

pub const LAUNCH_AGENT_LABEL: &str = "dev.fract.Fract";

/// The Fract.app this program runs from, if it runs from one.
pub fn app_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    (macos.ends_with("Contents/MacOS") && bundle.extension().is_some_and(|e| e == "app")).then(|| bundle.to_path_buf())
}
