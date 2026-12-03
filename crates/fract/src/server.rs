//! The control socket. Only the user who runs the daemon may connect: the
//! socket file is private (mode 0600, in a 0700 folder) and every client's
//! user id is checked on connect.

use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::Duration;

use fract_core::ipc::{Request, error_line, parse_request};
use fract_macos::log;

use crate::daemon::Msg;

/// How long a client waits for the reactor. A healthy reactor answers in
/// microseconds; this only guards against a bug.
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

/// Binds the socket, replacing a stale file left by a crashed daemon but
/// refusing to start next to a live one.
pub fn bind(path: &Path) -> io::Result<UnixListener> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    let listener = match UnixListener::bind(path) {
        Ok(l) => l,
        Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
            if UnixStream::connect(path).is_ok() {
                return Err(io::Error::other("another Fract daemon is already running"));
            }
            fs::remove_file(path)?;
            UnixListener::bind(path)?
        }
        Err(e) => return Err(e),
    };
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

pub fn serve(listener: UnixListener, tx: Sender<Msg>) {
    thread::Builder::new()
        .name("socket".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                if !same_user(&stream) {
                    log!("refused a socket client owned by another user");
                    continue;
                }
                let tx = tx.clone();
                let _ = thread::Builder::new().name("client".into()).spawn(move || {
                    let _ = handle(stream, tx);
                });
            }
        })
        .expect("spawn socket thread");
}

fn same_user(stream: &UnixStream) -> bool {
    let (mut uid, mut gid) = (0, 0);
    let ok = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } == 0;
    ok && uid == unsafe { libc::getuid() }
}

fn handle(stream: UnixStream, tx: Sender<Msg>) -> io::Result<()> {
    let reader = BufReader::new(stream.try_clone()?);
    let mut out = stream;
    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let request = match parse_request(&line) {
            Ok(r) => r,
            Err(e) => {
                writeln!(out, "{}", error_line(&e))?;
                continue;
            }
        };
        let (reply_tx, reply_rx) = mpsc::channel();
        let subscribe = request == Request::Subscribe;
        if tx.send(Msg::Request(request, reply_tx)).is_err() {
            writeln!(out, "{}", error_line("the daemon is shutting down"))?;
            return Ok(());
        }
        if subscribe {
            // Stream until the client hangs up; the next failed write ends it.
            // A client that stops reading (suspended, hung) fails a write
            // after this long, which drops its queue of events.
            out.set_write_timeout(Some(std::time::Duration::from_secs(5)))?;
            for line in reply_rx {
                writeln!(out, "{line}")?;
            }
            return Ok(());
        }
        let reply =
            reply_rx.recv_timeout(REPLY_TIMEOUT).unwrap_or_else(|_| error_line("the daemon did not answer in time"));
        writeln!(out, "{reply}")?;
    }
    Ok(())
}
