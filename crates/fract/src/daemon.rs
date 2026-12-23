//! The daemon: wires macOS events, app threads, the reactor and the socket.
//!
//! Threads:
//! - main: AppKit's run loop, only so NSWorkspace and NSScreen can deliver
//!   app, screen and mouse-up notifications.
//! - reactor: owns the model. Everything reaches it through one channel, and
//!   it never waits on another process.
//! - one per watched app: Accessibility reads and writes for that app only.
//! - event tap: key bindings, only while Fract manages windows.
//! - config watch: tells the reactor when the config file changed.
//! - manager watch: while tiling is on, checks every two seconds whether
//!   another window manager started (NSWorkspace does not announce menu bar
//!   apps such as AeroSpace).
//! - socket: accepts clients; one short-lived thread per client.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use fract_core::classify::Rules;
use fract_core::command::{self, Command};
use fract_core::config::Config;
use fract_core::ipc::{Request, error_line, event_line, ok_line};
use fract_core::model::{AppState, WindowId};
use fract_core::reactor::{Effect, Input, Reactor};
use fract_core::tiling::Journal;
use fract_macos::app_thread::{AppThread, Command as AppCommand, Sink};
use fract_macos::tap::{self, CommandSink};
use fract_macos::{display, log, processes, workspace};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

use crate::{config_watch, paths, server};

/// How often every app is rescanned even without notifications, to catch any
/// change a notification missed. Measured cost: about 0.2% of one core with a
/// one-second interval over 13 apps, so five seconds is negligible.
const SAFETY_RESCAN: Duration = Duration::from_secs(5);

/// How often the process table is checked for another window manager while
/// Fract tiles. One check takes well under a millisecond.
const MANAGER_CHECK: Duration = Duration::from_secs(2);

/// How often the Accessibility permission is checked while Fract tiles.
const TRUST_CHECK: Duration = Duration::from_secs(1);

/// Tiling is on; read by the manager watch thread.
static TILING_ON: AtomicBool = AtomicBool::new(false);

/// The reactor runs, so a quit must go through it (to unpark windows).
static REACTOR_RUNNING: AtomicBool = AtomicBool::new(false);

/// Bumped on every state file write, so a deletion that waited for apps to
/// confirm cannot remove a newer file.
static STATE_GENERATION: AtomicU64 = AtomicU64::new(0);

/// How long a quit or `enable off` waits for apps to confirm they moved
/// their windows back before giving up (the state file then stays).
const CONFIRM_WAIT: Duration = Duration::from_secs(3);

/// How long the start waits for every app's first scan; an app that never
/// answers must not hold back bringing windows back.
const STARTUP_WAIT: Duration = Duration::from_secs(5);

/// How often windows that could not be moved back are tried again.
const UNPARK_RETRY: Duration = Duration::from_secs(2);

/// Everything the reactor thread receives.
pub enum Msg {
    Input(Input),
    /// A client request; the reply line goes to the sender. For `subscribe`,
    /// the sender stays registered and receives every event line.
    Request(Request, Sender<String>),
    /// A key binding was pressed, at this time: its commands, in order.
    Hotkey(Vec<Command>, Instant),
    /// A signal asked the daemon to quit (SIGTERM, SIGINT, SIGHUP).
    Shutdown(String),
    /// The config file (or its folder) changed on disk.
    ConfigChanged,
    /// Every app running at startup has been reported.
    StartupListed,
    /// A menu bar item was picked: a command line, or "open-config" / "quit".
    MenuPick(String),
    /// The apps confirmed (true) or not (false) moving windows back after
    /// tiling stopped.
    UnparkDone(bool),
}

struct Options {
    /// Log how long each command takes, from request to frames written.
    timing: bool,
    config: PathBuf,
    /// For automated tests: manage only these processes' windows.
    only_pids: Vec<i32>,
}

fn options(args: &[String]) -> Result<Options, String> {
    let mut opts = Options { timing: false, config: paths::config(), only_pids: Vec::new() };
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--timing" => opts.timing = true,
            "--config" => opts.config = it.next().ok_or("--config needs a path")?.into(),
            "--only-pid" => {
                let pid = it.next().and_then(|p| p.parse().ok()).ok_or("--only-pid needs a process id")?;
                opts.only_pids.push(pid);
            }
            other => return Err(format!("unknown daemon option {other:?}")),
        }
    }
    Ok(opts)
}

pub fn run(args: &[String]) -> i32 {
    let opts = match options(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("fract daemon: {e}");
            return 2;
        }
    };
    fract_macos::log::init(&paths::log());
    log!("fract {} daemon starting (pid {})", env!("CARGO_PKG_VERSION"), std::process::id());
    // A test daemon (own socket or config) never writes the real config.
    if opts.config == paths::config()
        && std::env::var_os("FRACT_SOCKET").is_none()
        && let Some(line) = crate::tools::first_run_import(&opts.config)
    {
        log!("{line}");
    }
    // Quit signals are taken by one thread (below), so a quit can first
    // bring every parked window back. Blocked before any thread starts, so
    // every thread inherits the mask.
    let quit_signals = block_quit_signals();
    let Some(mtm) = MainThreadMarker::new() else {
        log!("the daemon must run on the main thread");
        return 1;
    };
    let (tx, rx) = mpsc::channel::<Msg>();
    {
        let tx = tx.clone();
        thread::Builder::new()
            .name("signals".into())
            .spawn(move || {
                let mut signal = 0;
                if unsafe { libc::sigwait(&quit_signals, &mut signal) } == 0 {
                    if !REACTOR_RUNNING.load(Ordering::Relaxed) {
                        // Still waiting for the permission: nothing is parked.
                        log!("quitting (signal {signal}) before managing anything");
                        std::process::exit(0);
                    }
                    let _ = tx.send(Msg::Shutdown(format!("signal {signal}")));
                }
            })
            .expect("spawn signal thread");
    }
    wait_for_trust();

    let socket = paths::socket();
    let listener = match server::bind(&socket) {
        Ok(l) => l,
        Err(e) => {
            log!("cannot open the control socket {}: {e}", socket.display());
            // Another daemon answers there: a clean exit, so launchd does
            // not restart this one every few seconds.
            let other_running = std::os::unix::net::UnixStream::connect(&socket).is_ok();
            return if other_running { 0 } else { 1 };
        }
    };
    log!("listening on {}", socket.display());

    let sink: Sink = {
        let tx = tx.clone();
        Arc::new(move |input| {
            let _ = tx.send(Msg::Input(input));
        })
    };
    let hotkeys: CommandSink = {
        let tx = tx.clone();
        Arc::new(move |commands| {
            let _ = tx.send(Msg::Hotkey(commands, Instant::now()));
        })
    };
    let journal = read_journal();
    fract_macos::app_thread::set_enhanced_marker_dir(paths::enhanced_markers(), boot_time());
    let _session = {
        let tx = tx.clone();
        fract_macos::session::observe(
            Arc::new(move |why| {
                let _ = tx.send(Msg::Shutdown(why));
            }),
            mtm,
        )
    };
    // Subscribe before listing, so an app that starts in between is not lost;
    // the reactor ignores the duplicate.
    let _observers = workspace::observe(sink.clone());
    let _display = display::observe(sink.clone(), mtm);
    {
        let tx = tx.clone();
        fract_macos::menubar::set_sink(Arc::new(move |pick| {
            let _ = tx.send(Msg::MenuPick(pick));
        }));
    }
    sink(display::screens(mtm));
    sink(Input::OtherManager(processes::other_window_manager().map(String::from)));
    for app in workspace::running_apps() {
        sink(Input::AppLaunched(app));
    }
    if let Some(pid) = workspace::frontmost_pid() {
        sink(Input::AppActivated(pid));
    }
    let _ = tx.send(Msg::StartupListed);
    watch_managers(sink.clone());
    {
        let tx = tx.clone();
        config_watch::spawn(opts.config.clone(), move || {
            let _ = tx.send(Msg::ConfigChanged);
        });
    }
    server::serve(listener, tx.clone());
    let mut reactor = Reactor::new(Rules::builtin());
    if !opts.only_pids.is_empty() {
        log!("test mode: managing only the windows of process {:?}", opts.only_pids);
        reactor.tiling.only_pids = Some(opts.only_pids.iter().copied().collect());
    }
    start_state_writer();
    let daemon = Daemon {
        tx: tx.clone(),
        listed_at: None,
        started: false,
        unpark_journal: None,
        unpark_retry: None,
        unpark_in_flight: false,
        reactor,
        threads: HashMap::new(),
        subscribers: Vec::new(),
        sink: sink.clone(),
        hotkeys,
        timing: opts.timing,
        config_path: opts.config,
        config_text: None,
        enable_when_scanned: false,
        listed: false,
        queued: Vec::new(),
        journal,
    };
    thread::Builder::new().name("reactor".into()).spawn(move || daemon.run(rx)).expect("spawn reactor thread");

    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    app.run();
    0
}

fn block_quit_signals() -> libc::sigset_t {
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(&mut set, sig);
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        set
    }
}

/// The state file a previous run left, if any.
fn read_journal() -> Option<Journal> {
    let text = std::fs::read_to_string(paths::state()).ok()?;
    match serde_json::from_str::<Journal>(&text) {
        Ok(j) if j.boot_time.is_some() && j.boot_time != boot_time() => {
            // Process ids repeat after a restart of the Mac, so the file could
            // name unrelated windows (hints.json covers restarts).
            log!("ignoring the state file of an earlier boot");
            None
        }
        Ok(j) => {
            log!("found the state file of a previous run");
            Some(j)
        }
        Err(e) => {
            log!("ignoring an unreadable state file: {e}");
            None
        }
    }
}

/// When the Mac started, in seconds since 1970.
fn boot_time() -> Option<u64> {
    let mut tv: libc::timeval = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of::<libc::timeval>();
    let mut mib = [libc::CTL_KERN, libc::KERN_BOOTTIME];
    let ok = unsafe {
        libc::sysctl(mib.as_mut_ptr(), 2, (&mut tv as *mut libc::timeval).cast(), &mut size, std::ptr::null_mut(), 0)
    } == 0;
    ok.then_some(tv.tv_sec as u64)
}

/// Reads the hints file into the reactor: the next start of tiling puts
/// windows on the workspaces they remember, after a restart of the Mac or of
/// Fract alone (a quit, an upgrade).
fn load_hints(reactor: &mut Reactor) {
    let Ok(text) = std::fs::read_to_string(paths::hints()) else { return };
    match serde_json::from_str::<fract_core::tiling::HintStore>(&text) {
        Ok(store) => {
            let rebooted = store.boot_time.is_some() && store.boot_time != boot_time();
            reactor.tiling.hint_store = store;
            if rebooted {
                log!("the Mac restarted since the hints were saved");
            }
            log!("windows go back to their remembered workspaces when tiling starts");
            reactor.tiling.use_hints_at_next_start(!rebooted);
        }
        Err(e) => log!("ignoring an unreadable hints file: {e}"),
    }
}

fn write_hints(store: &fract_core::tiling::HintStore) {
    let store = fract_core::tiling::HintStore { boot_time: boot_time(), ..store.clone() };
    match serde_json::to_vec(&store) {
        Ok(bytes) => {
            if let Err(e) = write_private(&paths::hints(), &bytes, true) {
                log!("cannot write the hints file: {e}");
            }
        }
        Err(e) => log!("cannot encode the hints: {e}"),
    }
}

/// Writes a file only its owner can read, through a temporary file and a
/// rename: a crash leaves the old file or the new one, never a torn one.
/// With `sync`, the bytes reach the disk first, so a power cut cannot tear
/// it either (needed only for files meant to outlive a restart).
fn write_private(path: &std::path::Path, bytes: &[u8], sync: bool) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let tmp = path.with_extension("tmp");
    let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    file.write_all(bytes)?;
    if sync {
        file.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

/// What the state file writer is asked to do, in order.
enum StateWrite {
    Save(Journal),
    /// Delete the file, unless a newer state was saved after this
    /// generation (tiling switched on again meanwhile).
    Forget(u64),
    /// Answer once everything before is on disk.
    Flush(Sender<()>),
}

static STATE_WRITER: std::sync::OnceLock<Sender<StateWrite>> = std::sync::OnceLock::new();

/// The state file is written by its own thread, so the reactor never waits
/// for the disk; a burst of changes (a held resize key) becomes one write
/// of the latest state. It is not synced to disk: it only has to survive a
/// crash of Fract, and after a power cut the Mac restarts, which makes the
/// file useless anyway (process ids do not survive that).
fn start_state_writer() {
    let (tx, rx) = mpsc::channel::<StateWrite>();
    let spawned = thread::Builder::new().name("state writer".into()).spawn(move || {
        let path = paths::state();
        let mut pending: Option<Journal> = None;
        let flush = |pending: &mut Option<Journal>| {
            if let Some(j) = pending.take() {
                let j = Journal { boot_time: boot_time(), ..j };
                let result = serde_json::to_vec(&j)
                    .map_err(std::io::Error::other)
                    .and_then(|bytes| write_private(&path, &bytes, false));
                if let Err(e) = result {
                    log!("cannot write the state file {}: {e}", path.display());
                }
            }
        };
        while let Ok(first) = rx.recv() {
            let mut next = Some(first);
            while let Some(message) = next {
                match message {
                    StateWrite::Save(j) => pending = Some(j),
                    StateWrite::Forget(generation) => {
                        if STATE_GENERATION.load(Ordering::SeqCst) == generation {
                            pending = None;
                            match std::fs::remove_file(&path) {
                                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                                    log!("cannot delete the state file {}: {e}", path.display());
                                }
                                _ => {}
                            }
                        }
                    }
                    StateWrite::Flush(done) => {
                        flush(&mut pending);
                        let _ = done.send(());
                    }
                }
                next = rx.try_recv().ok();
            }
            flush(&mut pending);
        }
    });
    match spawned {
        Ok(_) => {
            let _ = STATE_WRITER.set(tx);
        }
        Err(e) => log!("cannot start the state file writer: {e}"),
    }
}

/// Queues a new state file.
fn save_journal(journal: &Journal) {
    STATE_GENERATION.fetch_add(1, Ordering::SeqCst);
    if let Some(w) = STATE_WRITER.get() {
        let _ = w.send(StateWrite::Save(journal.clone()));
    }
}

/// Queues deleting the state file, unless a newer one is saved after
/// `generation`.
fn forget_journal(generation: u64) {
    if let Some(w) = STATE_WRITER.get() {
        let _ = w.send(StateWrite::Forget(generation));
    }
}

/// Waits (briefly) until every queued state file change is on disk.
fn flush_journal() {
    let (done_tx, done_rx) = mpsc::channel();
    if let Some(w) = STATE_WRITER.get()
        && w.send(StateWrite::Flush(done_tx)).is_ok()
    {
        let _ = done_rx.recv_timeout(Duration::from_secs(2));
    }
}

/// Splits effects into frame writes, whether the state file should be
/// dropped, and everything else.
#[allow(clippy::type_complexity)]
fn split_unpark(fx: Vec<Effect>) -> (Vec<(i32, Vec<(u32, fract_core::model::Rect)>)>, bool, Vec<Effect>) {
    let mut writes = Vec::new();
    let mut forget = false;
    let mut rest = Vec::new();
    for effect in fx {
        match effect {
            Effect::SetFrames { pid, frames } => writes.push((pid, frames)),
            Effect::SaveState(None) => forget = true,
            other => rest.push(other),
        }
    }
    (writes, forget, rest)
}

/// What a quit writes: the state file, and the hints with the whole layout,
/// from which the next start puts every window back.
fn to_save_on_quit(fx: Vec<Effect>) -> (Option<Journal>, Option<fract_core::tiling::HintStore>) {
    let (mut journal, mut hints) = (None, None);
    for effect in fx {
        match effect {
            Effect::SaveState(Some(j)) => journal = Some(j),
            Effect::SaveHints(store) => hints = Some(store),
            _ => {}
        }
    }
    (journal, hints)
}

/// Waits (up to `CONFIRM_WAIT`) for every app to report its moves succeeded.
fn wait_confirmed(confirmations: Vec<Receiver<bool>>) -> bool {
    let deadline = Instant::now() + CONFIRM_WAIT;
    let mut all = true;
    for rx in confirmations {
        let left = deadline.saturating_duration_since(Instant::now());
        if rx.recv_timeout(left) != Ok(true) {
            all = false;
        }
    }
    if !all {
        log!("not every app confirmed moving its windows back; the state file stays for the next start");
    }
    all
}

/// Starts a program without waiting for it; a thread reaps it.
fn spawn(args: &[String], env: &[(String, String)]) {
    let Some((program, rest)) = args.split_first() else { return };
    let child = std::process::Command::new(program)
        .args(rest)
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    match child {
        Ok(mut child) => {
            let program = program.clone();
            let _ = thread::Builder::new().name("child".into()).spawn(move || {
                if let Ok(status) = child.wait()
                    && !status.success()
                {
                    log!("{program} ended with {status}");
                }
            });
        }
        Err(e) => log!("cannot start {program}: {e}"),
    }
}

/// While tiling is on, reports another window manager starting or quitting,
/// and the Accessibility permission being switched off or on.
fn watch_managers(sink: Sink) {
    let spawned = thread::Builder::new().name("manager watch".into()).spawn(move || {
        let mut last: Option<Option<&str>> = None;
        let mut trusted: Option<bool> = None;
        let mut last_manager_check = Instant::now();
        loop {
            thread::sleep(TRUST_CHECK);
            if !TILING_ON.load(Ordering::Relaxed) {
                last = None;
                trusted = None;
                continue;
            }
            let now_trusted = fract_macos::is_trusted();
            if trusted != Some(now_trusted) {
                trusted = Some(now_trusted);
                sink(Input::Trusted(now_trusted));
            }
            if last_manager_check.elapsed() < MANAGER_CHECK {
                continue;
            }
            last_manager_check = Instant::now();
            let now = processes::other_window_manager();
            if last != Some(now) {
                last = Some(now);
                sink(Input::OtherManager(now.map(String::from)));
            }
        }
    });
    if let Err(e) = spawned {
        log!("cannot start the window manager watch: {e}");
    }
}

/// Waits until the user switches Fract on in the Accessibility settings.
/// Never shows a prompt itself.
fn wait_for_trust() {
    if fract_macos::is_trusted() {
        return;
    }
    log!(
        "waiting for the Accessibility permission: System Settings > Privacy & Security > Accessibility \
         (named \"Device Control and Data Access\" on some macOS 27 versions); switch on Fract"
    );
    while !fract_macos::is_trusted() {
        thread::sleep(Duration::from_secs(2));
    }
    log!("Accessibility permission granted");
}

/// The reactor thread's state: the reactor plus what carries out its effects.
struct Daemon {
    /// The daemon's own message channel, for helper threads to answer on.
    tx: Sender<Msg>,
    /// When every app running at startup had been reported.
    listed_at: Option<Instant>,
    /// The start (switching tiling on, or bringing windows back) has run.
    started: bool,
    /// The layout the last unpark came from, to try again if apps did not
    /// confirm moving their windows back.
    unpark_journal: Option<Journal>,
    /// When to try bringing windows back again.
    unpark_retry: Option<Instant>,
    /// An unpark is waiting for the apps' confirmation.
    unpark_in_flight: bool,
    reactor: Reactor,
    threads: HashMap<i32, AppThread>,
    subscribers: Vec<Sender<String>>,
    sink: Sink,
    hotkeys: CommandSink,
    timing: bool,
    config_path: PathBuf,
    /// The text of the config file last loaded (`Some(None)`: no file), to
    /// skip reloads that change nothing. `None` until the first load.
    config_text: Option<Option<String>>,
    /// `start-enabled` is set: switch tiling on once every app has been scanned,
    /// so the first layout follows the windows' screen order.
    enable_when_scanned: bool,
    /// Every app running at startup has been reported to the reactor.
    listed: bool,
    /// Commands the reactor handed over (from callbacks), run after the
    /// current message.
    queued: Vec<Command>,
    /// The state file of the previous run, used once every app is scanned.
    journal: Option<Journal>,
}

impl Daemon {
    fn run(mut self, rx: Receiver<Msg>) {
        REACTOR_RUNNING.store(true, Ordering::Relaxed);
        load_hints(&mut self.reactor);
        let _ = self.reload_config();
        self.enable_when_scanned = self.reactor.tiling.config.start_enabled;
        for msg in rx {
            match msg {
                Msg::Input(input) => {
                    let fx = self.reactor.handle(input);
                    self.apply(fx, None);
                    self.maybe_start();
                    self.retry_unpark();
                }
                Msg::UnparkDone(ok) => self.unpark_done(ok),
                Msg::Hotkey(commands, pressed) => {
                    for command in &commands {
                        if let Err(e) = self.run_command(command, pressed, None) {
                            log!("key binding {command:?}: {e}");
                            break;
                        }
                    }
                }
                Msg::Shutdown(why) => self.shutdown(&why),
                Msg::ConfigChanged => {
                    let _ = self.reload_config();
                }
                Msg::MenuPick(pick) => self.menu_pick(&pick),
                Msg::StartupListed => {
                    self.listed = true;
                    self.listed_at = Some(Instant::now());
                    self.wake_after(STARTUP_WAIT);
                    self.maybe_start();
                }
                Msg::Request(request, reply) => self.request(request, reply),
            }
            // Commands callbacks handed over; bounded in case they queue more.
            for _ in 0..8 {
                let queued = std::mem::take(&mut self.queued);
                if queued.is_empty() {
                    break;
                }
                for c in queued {
                    if let Err(e) = self.run_command(&c, Instant::now(), None) {
                        log!("callback {c:?}: {e}");
                    }
                }
            }
        }
    }

    /// Once every app has been listed and scanned: switch tiling on if
    /// `start-enabled` is set (restoring the previous run's workspaces), and
    /// otherwise bring back any window a previous run left parked.
    fn maybe_start(&mut self) {
        if self.started || !self.listed {
            return;
        }
        let scanning = self.reactor.model.apps.values().any(|a| a.state == AppState::Scanning);
        // An app that never finishes its first scan does not hold the start
        // back for more than a few seconds.
        if scanning && self.listed_at.is_some_and(|at| at.elapsed() < STARTUP_WAIT) {
            return;
        }
        if !self.reactor.lists_are_true(Instant::now()) {
            // At login, after a crash or an upgrade, while locked or behind a
            // fullscreen window: try again once every app lists its windows.
            return;
        }
        self.started = true;
        self.refresh_other_manager();
        let journal = self.journal.take();
        if std::mem::take(&mut self.enable_when_scanned) {
            // A state file left by a crash is newer than the layout the
            // hints file kept from the last clean stop.
            if journal.is_some() {
                self.reactor.tiling.restore_from = journal.clone();
            }
            match self.run_command(&Command::Enable(command::Toggle::On), Instant::now(), None) {
                Ok(()) => return,
                Err(e) => log!("start-enabled is set, but tiling stays off: {e}"),
            }
            self.reactor.tiling.restore_from = None;
        }
        // Windows a previous run left parked: those the state file lists,
        // and any sitting exactly where Fract parks windows (a logout or a
        // restart of the Mac that skipped bringing them back).
        self.unpark_journal = journal.clone();
        let fx = self.reactor.recover(journal.as_ref(), false);
        self.apply(fx, None);
    }

    /// Sends `Input::Tick` after this long.
    fn wake_after(&self, after: Duration) {
        let sink = self.sink.clone();
        let _ = thread::Builder::new().name("wake".into()).spawn(move || {
            thread::sleep(after);
            sink(Input::Tick);
        });
    }

    /// The apps answered an unpark: all moved, or some did not.
    fn unpark_done(&mut self, ok: bool) {
        self.unpark_in_flight = false;
        if ok || self.reactor.tiling.enabled {
            self.unpark_journal = None;
            self.unpark_retry = None;
            let fx = self.reactor.set_problem("unpark", None);
            self.apply(fx, None);
            return;
        }
        let fx = self.reactor.set_problem(
            "unpark",
            Some(
                "Some windows could not be brought back yet (an app is not responding); Fract keeps trying. \
                 fract recover moves every window left off screen"
                    .into(),
            ),
        );
        self.apply(fx, None);
        self.unpark_retry = Some(Instant::now() + UNPARK_RETRY);
        self.wake_after(UNPARK_RETRY);
    }

    /// Tries again to bring back windows an app did not move back.
    fn retry_unpark(&mut self) {
        if self.reactor.tiling.enabled {
            self.unpark_retry = None;
            return;
        }
        if self.unpark_in_flight || self.unpark_retry.is_none_or(|at| Instant::now() < at) {
            return;
        }
        if !fract_macos::is_trusted() {
            // Nothing can move without the permission; wait for it.
            self.unpark_retry = Some(Instant::now() + UNPARK_RETRY);
            self.wake_after(UNPARK_RETRY);
            return;
        }
        self.unpark_retry = None;
        let fx = self.reactor.recover(self.unpark_journal.as_ref(), false);
        self.apply(fx, None);
    }

    /// A menu bar pick: a command, or opening the config, or quitting.
    fn menu_pick(&mut self, pick: &str) {
        match pick {
            "quit" => self.shutdown("menu bar"),
            _ if pick.starts_with(fract_macos::menubar::WORKSPACE_PICK) => {
                let name = pick[fract_macos::menubar::WORKSPACE_PICK.len()..].to_string();
                let c = Command::Workspace(command::WorkspaceTarget::Name(name));
                if let Err(e) = self.run_command(&c, Instant::now(), None) {
                    log!("menu {pick:?}: {e}");
                }
            }
            "open-config" => {
                if !self.config_path.exists() {
                    if let Some(dir) = self.config_path.parent() {
                        let _ = std::fs::create_dir_all(dir);
                    }
                    let starter = "# Fract config: only what you change. Settings left out keep the built-in\n\
                                   # values (config/default-config.toml in Fract's repository). For example:\n\
                                   #\n\
                                   # gaps = 8\n\
                                   # [workspaces]\n\
                                   # keys = \"1-9 a-z\"\n\
                                   # [apps]\n\
                                   # \"com.apple.finder\" = \"float\"\n\
                                   # Slack = 3\n";
                    let _ = std::fs::write(&self.config_path, starter);
                }
                spawn(&["/usr/bin/open".into(), "-t".into(), self.config_path.display().to_string()], &[]);
            }
            line => match command::parse(line).and_then(|c| self.run_command(&c, Instant::now(), None)) {
                Ok(()) => {}
                Err(e) => log!("menu {line:?}: {e}"),
            },
        }
    }

    /// Looks for another window manager now (the watch only runs while
    /// tiling is on).
    fn refresh_other_manager(&mut self) {
        let fx = self.reactor.handle(Input::OtherManager(processes::other_window_manager().map(String::from)));
        self.apply(fx, None);
    }

    /// Brings every parked window back, waits (briefly) for the apps to move
    /// them, and quits. A clean exit, so launchd does not restart it.
    fn shutdown(&mut self, why: &str) -> ! {
        log!("quitting ({why})");
        let mut fx = Vec::new();
        if self.reactor.tiling.enabled {
            fx = self.reactor.run(&Command::Enable(command::Toggle::Off)).1;
        }
        let (writes, forget, rest) = split_unpark(fx);
        let (journal, hints) = to_save_on_quit(rest);
        if let Some(j) = journal {
            save_journal(&j);
        }
        if let Some(store) = hints {
            write_hints(&store);
        }
        let generation = STATE_GENERATION.load(Ordering::SeqCst);
        let confirmations = self.send_confirmed(writes);
        if forget && wait_confirmed(confirmations) {
            forget_journal(generation);
        }
        flush_journal();
        log!("bye");
        std::process::exit(0);
    }

    /// Sends frame writes that report back when done.
    fn send_confirmed(&self, writes: Vec<(i32, Vec<(u32, fract_core::model::Rect)>)>) -> Vec<Receiver<bool>> {
        let mut confirmations = Vec::new();
        for (pid, frames) in writes {
            let (done_tx, done_rx) = mpsc::channel();
            if self
                .threads
                .get(&pid)
                .is_some_and(|t| t.send(AppCommand::SetFrames { frames, issued: None, done: Some(done_tx) }))
            {
                confirmations.push(done_rx);
            } else {
                // No thread to move this app's windows: they stay parked.
                let (failed_tx, failed_rx) = mpsc::channel();
                let _ = failed_tx.send(false);
                confirmations.push(failed_rx);
            }
        }
        confirmations
    }

    fn run_command(&mut self, command: &Command, issued: Instant, target: Option<WindowId>) -> Result<(), String> {
        // One line per command, so the log shows what was asked before what
        // happened. The program line of exec-and-forget is left out.
        match command {
            Command::ExecAndForget(_) => log!("command ExecAndForget"),
            c => log!("command {c:?}"),
        }
        if *command == Command::ReloadConfig {
            return self.reload_config();
        }
        if let Command::Enable(toggle) = command
            && !self.started
        {
            // Apps are still being scanned: starting now would find no window
            // to put back on its workspace. Start once the scans are done.
            let on = match toggle {
                command::Toggle::On => true,
                command::Toggle::Off => false,
                command::Toggle::Toggle => !self.enable_when_scanned,
            };
            self.enable_when_scanned = on;
            if on {
                log!(
                    "tiling starts once every app is scanned, the screen is unlocked and no fullscreen window is in front"
                );
            }
            return Ok(());
        }
        if matches!(command, Command::Enable(_)) && !matches!(command, Command::Enable(command::Toggle::Off)) {
            // Look again right now: the last report may be two seconds old.
            let fx = self.reactor.handle(Input::OtherManager(processes::other_window_manager().map(String::from)));
            self.apply(fx, None);
        }
        let (result, fx) = self.reactor.run_on(command, Instant::now(), target);
        self.apply(fx, Some(issued));
        if self.timing {
            log!("timing: {command:?} took {:.3} ms in Fract", issued.elapsed().as_secs_f64() * 1000.0);
        }
        result
    }

    /// Reads the config file and switches to it. A missing file means the
    /// built-in config; a broken one keeps the config in use.
    fn reload_config(&mut self) -> Result<(), String> {
        let text = match std::fs::read_to_string(&self.config_path) {
            Ok(t) => Some(t),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                let msg = format!("cannot read {}: {e}", self.config_path.display());
                let fx = self.reactor.set_problem("config", Some(format!("Config not loaded: {msg}")));
                self.apply(fx, None);
                return Err(msg);
            }
        };
        if self.config_text.as_ref() == Some(&text) {
            return Ok(());
        }
        let layout = crate::tools::keyboard_layout();
        let config = match &text {
            Some(t) => Config::parse_for(t, layout).map_err(|e| format!("{}: {e}", self.config_path.display())),
            None => Ok(Config::builtin_for(layout)),
        };
        match config {
            Ok(config) => {
                log!(
                    "config: {} ({} key bindings, {:?} keyboard)",
                    if text.is_some() { self.config_path.display().to_string() } else { "built-in".into() },
                    config.modes.values().map(|b| b.len()).sum::<usize>(),
                    config.key_mapping
                );
                self.config_text = Some(text);
                let mut fx = self.reactor.set_config(config);
                fx.extend(self.reactor.set_problem("config", None));
                self.apply(fx, None);
                Ok(())
            }
            Err(e) => {
                let fx =
                    self.reactor.set_problem("config", Some(format!("Config not loaded, the previous one stays: {e}")));
                self.apply(fx, None);
                Err(e)
            }
        }
    }

    fn request(&mut self, request: Request, reply: Sender<String>) {
        match request {
            Request::Subscribe => {
                if reply.send(ok_line(self.reactor.tree())).is_ok() {
                    self.subscribers.push(reply);
                }
            }
            Request::Run { args } => {
                let words: Vec<&str> = args.iter().map(String::as_str).collect();
                let exec_allowed = self.reactor.tiling.config.exec_from_command_line;
                let parsed = command::parse_targeted(&words).and_then(|(c, target)| match c {
                    // Any program that can reach the socket could start
                    // programs as a child of Fract.
                    Command::ExecAndForget(_) if !exec_allowed => {
                        Err("exec-and-forget from the command line is off; set exec-from-command-line = true in the \
                         config to allow it"
                            .to_string())
                    }
                    c => Ok((c, target)),
                });
                let line =
                    match parsed.and_then(|(c, target)| self.run_command(&c, Instant::now(), target.map(WindowId))) {
                        Ok(()) => ok_line(serde_json::Value::Null),
                        Err(e) => error_line(&e),
                    };
                let _ = reply.send(line);
            }
            Request::DebugWindow { window_id } => {
                let model = &self.reactor.model;
                if model.hide_titles {
                    let _ = reply.send(error_line("debug-window is off because command-line-titles = false"));
                    return;
                }
                let Some(window) = model.windows.get(&WindowId(window_id)) else {
                    let _ = reply.send(error_line(&format!("no window with id {window_id}; see fract list-windows")));
                    return;
                };
                let app = model.apps.get(&window.pid);
                let extra = serde_json::json!({
                    "window": model.window_view(window),
                    "app": app.map(|a| model.app_view(a)),
                    "app-focused": app.is_some_and(|a| a.focused == Some(window.info.native_id)),
                    "settled": window.settled,
                    "read": window.info,
                });
                let command = AppCommand::Dump { native_id: window.info.native_id, extra, reply: reply.clone() };
                if !self.threads.get(&window.pid).is_some_and(|t| t.send(command)) {
                    let _ = reply.send(error_line("the app's thread is not running"));
                }
            }
            Request::Recover => {
                self.refresh_other_manager();
                let line = if self.reactor.tiling.enabled {
                    error_line(
                        "tiling is on and parks windows on purpose; run fract enable off to bring every window back",
                    )
                } else {
                    let fx = self.reactor.recover(None, true);
                    let moved = fx.iter().filter(|e| matches!(e, Effect::SetFrames { .. })).count();
                    self.apply(fx, None);
                    ok_line(serde_json::json!({ "apps": moved }))
                };
                let _ = reply.send(line);
            }
            Request::Quit => {
                let _ = reply.send(ok_line(serde_json::Value::Null));
                self.shutdown("quit request");
            }
            other => {
                if matches!(other, Request::Ping | Request::Tree) && !self.reactor.tiling.enabled {
                    // The watch only runs while tiling is on; look now.
                    self.refresh_other_manager();
                }
                let line = self.reactor.answer(&other).unwrap_or_else(|| error_line("unsupported request"));
                let _ = reply.send(line);
            }
        }
    }

    /// Carries out the reactor's effects. `issued` is when the command that
    /// caused them arrived, for `--timing`. When the effects bring every
    /// window back and drop the state file (`enable off`), the file is
    /// deleted only after the apps confirm the moves.
    fn apply(&mut self, fx: Vec<Effect>, issued: Option<Instant>) {
        let fx = if fx.contains(&Effect::SaveState(None)) {
            let (writes, _, rest) = split_unpark(fx);
            if !self.reactor.tiling.enabled
                && let Some(j) = self.reactor.tiling.restore_from.clone()
            {
                self.unpark_journal = Some(j); // tiling just stopped
            }
            let confirmations = self.send_confirmed(writes);
            let generation = STATE_GENERATION.load(Ordering::SeqCst);
            self.unpark_in_flight = true;
            let tx = self.tx.clone();
            let _ = thread::Builder::new().name("forget state".into()).spawn(move || {
                let ok = wait_confirmed(confirmations);
                if ok {
                    forget_journal(generation);
                }
                let _ = tx.send(Msg::UnparkDone(ok));
            });
            rest
        } else {
            fx
        };
        let mut problems = Vec::new();
        TILING_ON.store(self.reactor.tiling.enabled, Ordering::Relaxed);
        for effect in fx {
            match effect {
                Effect::StartApp(info) => {
                    let pid = info.pid;
                    self.threads.insert(pid, AppThread::spawn(info, self.sink.clone(), SAFETY_RESCAN));
                }
                Effect::StopApp(pid) => {
                    if let Some(t) = self.threads.remove(&pid) {
                        t.send(AppCommand::Stop);
                    }
                }
                Effect::Publish(event) => {
                    let line = event_line(&event);
                    self.subscribers.retain(|s| s.send(line.clone()).is_ok());
                }
                Effect::Log(message) => log!("{message}"),
                Effect::SetFrames { pid, frames } => {
                    let issued = issued.filter(|_| self.timing);
                    self.send(pid, AppCommand::SetFrames { frames, issued, done: None });
                }
                Effect::SaveState(Some(journal)) => save_journal(&journal),
                Effect::SaveState(None) => {} // handled above
                Effect::SaveHints(store) => write_hints(&store),
                Effect::MoveMouse { x, y, unless_inside } => display::move_mouse(x, y, unless_inside),
                Effect::Spawn { args, env } => spawn(&args, &env),
                Effect::SetWindowFlag { pid, native_id, attribute, value } => {
                    self.send(pid, AppCommand::SetFlag { native_id, attribute, value });
                }
                Effect::MenuBar(state) => fract_macos::menubar::show(state),
                Effect::BindingsPaused(paused) => tap::set_paused(paused),
                Effect::RunCommand(c) => self.queued.push(c),
                Effect::WakeAfter(after) => self.wake_after(after),
                Effect::Focus { pid, native_id } => self.send(pid, AppCommand::Focus(native_id)),
                Effect::Raise { pid, native_id } => self.send(pid, AppCommand::Raise(native_id)),
                Effect::RescanAll => {
                    for t in self.threads.values() {
                        t.send(AppCommand::Rescan);
                    }
                }
                Effect::Close { pid, native_id } => self.send(pid, AppCommand::Close(native_id)),
                Effect::Hotkeys(bindings) => match tap::set_bindings(bindings, &self.hotkeys) {
                    Ok(()) => problems.push(None),
                    Err(e) => problems.push(Some(format!("Key bindings are off: {e}"))),
                },
            }
        }
        for problem in problems {
            let fx = self.reactor.set_problem("keys", problem);
            self.apply(fx, None);
        }
    }

    fn send(&self, pid: i32, command: AppCommand) {
        if !self.threads.get(&pid).is_some_and(|t| t.send(command)) {
            log!("no thread for app {pid}; dropped a window command");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Version 0.1.0 left the layout out: after every restart of Fract the
    /// windows were placed by their titles and apps alone.
    #[test]
    fn a_quit_saves_the_layout_for_the_next_start() {
        let mut reactor = Reactor::new(fract_core::classify::Rules::builtin());
        reactor.run(&Command::Enable(command::Toggle::On)).0.unwrap();
        let (_, fx) = reactor.run(&Command::Enable(command::Toggle::Off));
        let (_, _, rest) = split_unpark(fx);
        let (_, hints) = to_save_on_quit(rest);
        assert!(hints.expect("the hints are saved").layout.is_some());
    }
}
