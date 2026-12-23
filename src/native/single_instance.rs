//! `app.requestSingleInstanceLock()` + `app.on('second-instance')`
//! (upstream `electron/main.js:576, 8866`).
//!
//! The first process holds an exclusive `flock` on `rs-instance.lock` in the
//! app data directory and listens on a Unix socket; a second process finds
//! the lock taken, tells the first one to focus its window and exits. The
//! lock is keyed by the data directory, so an isolated `HOME` (the driver)
//! runs independently of the user's instance.

use std::path::{Path, PathBuf};

/// The lock file beside the rewrite's other `rs-*` files.
pub const LOCK_FILE: &str = "rs-instance.lock";

/// What `acquire` found.
pub enum Instance {
    /// This process is the only instance. Each message on `focus` is a
    /// second launch asking for the window (`second-instance`).
    Primary { focus: async_channel::Receiver<()>, _guard: Guard },
    /// Another instance holds the lock (and was asked to focus).
    Secondary,
}

/// Keeps the lock and removes the socket on drop.
pub struct Guard {
    _file: std::fs::File,
    socket: Option<PathBuf>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(socket) = &self.socket {
            let _ = std::fs::remove_file(socket);
        }
    }
}

/// The socket path: in the temp dir (Unix socket paths are limited to ~104
/// bytes, too short for some data directories), keyed by the data dir.
pub fn socket_path(dir: &Path) -> PathBuf {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in dir.to_string_lossy().bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    std::env::temp_dir().join(format!("token-monitor-rs-{hash:016x}.sock"))
}

/// `requestSingleInstanceLock()`. Errors opening the lock (no data dir,
/// read-only disk) never keep the app from starting.
pub fn acquire(dir: &Path) -> Instance {
    let (focus_tx, focus) = async_channel::unbounded();
    let _ = std::fs::create_dir_all(dir);
    let Ok(file) = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join(LOCK_FILE))
    else {
        return Instance::Primary { focus, _guard: Guard { _file: tempfile_fallback(), socket: None } };
    };
    if !imp::try_lock(&file) {
        imp::signal(&socket_path(dir));
        return Instance::Secondary;
    }
    let socket = imp::listen(&socket_path(dir), focus_tx);
    Instance::Primary { focus, _guard: Guard { _file: file, socket } }
}

/// A placeholder handle when the lock file cannot be opened.
fn tempfile_fallback() -> std::fs::File {
    #[cfg(unix)]
    let null = "/dev/null";
    #[cfg(not(unix))]
    let null = "NUL";
    std::fs::File::open(null).expect("null device")
}

#[cfg(unix)]
mod imp {
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};

    pub fn try_lock(file: &std::fs::File) -> bool {
        // SAFETY: flock on an fd we own.
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
    }

    /// The second instance: ask the first one to focus.
    pub fn signal(socket: &Path) {
        if let Ok(mut stream) = UnixStream::connect(socket) {
            let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(1)));
            let _ = stream.write_all(b"focus\n");
        }
    }

    pub fn listen(socket: &Path, tx: async_channel::Sender<()>) -> Option<PathBuf> {
        // We hold the lock, so any socket file left behind is stale.
        let _ = std::fs::remove_file(socket);
        let listener = UnixListener::bind(socket).ok()?;
        std::thread::Builder::new()
            .name("single-instance".into())
            .spawn(move || {
                for mut stream in listener.incoming().flatten() {
                    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(1)));
                    let mut buf = [0u8; 16];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    if buf[..n].starts_with(b"focus") && tx.send_blocking(()).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(socket.to_path_buf())
    }
}

/// Windows (compile-checked only, unverified here): the lock is the same
/// exclusive file lock (`LockFileEx` through `File::try_lock`); the focus
/// hand-off is a loopback TCP listener whose port sits in `rs-instance.port`
/// beside the lock (named pipes need a Win32 binding this crate lacks).
#[cfg(not(unix))]
mod imp {
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    fn port_file(socket: &Path) -> PathBuf {
        socket.with_extension("port")
    }

    pub fn try_lock(file: &std::fs::File) -> bool {
        file.try_lock().is_ok()
    }

    pub fn signal(socket: &Path) {
        let Some(port) = std::fs::read_to_string(port_file(socket)).ok().and_then(|p| p.trim().parse::<u16>().ok())
        else {
            return;
        };
        let addr = (Ipv4Addr::LOCALHOST, port).into();
        if let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(1)) {
            let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
            let _ = stream.write_all(b"focus\n");
        }
    }

    pub fn listen(socket: &Path, tx: async_channel::Sender<()>) -> Option<PathBuf> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
        let port = listener.local_addr().ok()?.port();
        std::fs::write(port_file(socket), port.to_string()).ok()?;
        std::thread::Builder::new()
            .name("single-instance".into())
            .spawn(move || {
                for mut stream in listener.incoming().flatten() {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                    let mut buf = [0u8; 16];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    if buf[..n].starts_with(b"focus") && tx.send_blocking(()).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(port_file(socket))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn second_acquire_signals_the_first() {
        let dir = std::env::temp_dir().join(format!("tm-si-test-{}", std::process::id()));
        let first = acquire(&dir);
        let Instance::Primary { focus, _guard } = first else { panic!("first must be primary") };
        // flock is per open file description, so a second open in this
        // process conflicts like another process would.
        assert!(matches!(acquire(&dir), Instance::Secondary));
        let got = focus.recv_blocking();
        assert!(got.is_ok());
        drop(_guard);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
