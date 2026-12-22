//! Bounded, cancellable tokscale subprocesses for the side tasks (self-sync,
//! pricing refresh, WSL probes).
//!
//! Upstream runs these through `spawnTokscaleJson` / `runTokscaleSubcommand`
//! with a timeout, an `AbortSignal` and optional process-tree termination
//! (`subprocessTermination.js`). This is the blocking equivalent: call it from
//! a background thread, never the UI thread.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// `MAX_TOKSCALE_STDERR_LENGTH`.
const MAX_STDERR: usize = 64 * 1024;
const POLL: Duration = Duration::from_millis(20);
/// Grace between SIGTERM and SIGKILL when tearing a tree down.
const KILL_GRACE: Duration = Duration::from_millis(1500);

/// A shared cancellation flag (upstream's `AbortSignal`). Cloning shares it.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// A finished process (any exit status).
#[derive(Debug, Clone, Default)]
pub struct ProcessOutput {
    /// `None` when killed by a signal.
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    /// First 64 KiB of stderr, lossily decoded.
    pub stderr: String,
}

impl ProcessOutput {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

#[derive(Debug)]
pub enum RunError {
    /// The binary could not be started (`spawn` failure stage).
    Spawn(std::io::Error),
    /// The deadline passed; the process was terminated (`timeout` stage).
    Timeout(Duration),
    /// The token was cancelled; the process was terminated.
    Cancelled,
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunError::Spawn(e) => write!(f, "failed to start tokscale: {e}"),
            RunError::Timeout(d) => write!(f, "tokscale timed out after {}ms", d.as_millis()),
            RunError::Cancelled => f.write_str("tokscale run cancelled"),
        }
    }
}

impl std::error::Error for RunError {}

/// `RESTORE_PRIORITY_AFTER_MS`: a scan runs below normal priority for its
/// first ten seconds only (the long-scan part), then gets its class back.
pub const RESTORE_PRIORITY_AFTER: Duration = Duration::from_secs(10);

/// `lowerSubprocessPriority` (`subprocessPriority.js`): Windows only. A child
/// not already at or below `BELOW_NORMAL` drops to it and is restored after
/// [`RESTORE_PRIORITY_AFTER`]. Returns whether the priority was lowered.
/// Elsewhere a no-op, as upstream.
pub fn lower_subprocess_priority(pid: u32) -> bool {
    #[cfg(windows)]
    {
        windows_priority::lower(pid, RESTORE_PRIORITY_AFTER)
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        false
    }
}

#[cfg(windows)]
mod windows_priority {
    use std::time::Duration;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        BELOW_NORMAL_PRIORITY_CLASS, GetPriorityClass, IDLE_PRIORITY_CLASS, OpenProcess,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION, SetPriorityClass,
    };

    fn with_process<R>(pid: u32, f: impl FnOnce(windows_sys::Win32::Foundation::HANDLE) -> R) -> Option<R> {
        // SAFETY: plain Win32 calls on a handle we open and close here.
        unsafe {
            let handle = OpenProcess(PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return None;
            }
            let out = f(handle);
            CloseHandle(handle);
            Some(out)
        }
    }

    pub fn lower(pid: u32, restore_after: Duration) -> bool {
        // SAFETY: see `with_process`.
        let initial = with_process(pid, |h| unsafe { GetPriorityClass(h) }).unwrap_or(0);
        if initial == 0 || initial == IDLE_PRIORITY_CLASS || initial == BELOW_NORMAL_PRIORITY_CLASS {
            return false;
        }
        let lowered =
            with_process(pid, |h| unsafe { SetPriorityClass(h, BELOW_NORMAL_PRIORITY_CLASS) != 0 }) == Some(true);
        if lowered {
            let _ = std::thread::Builder::new().name("tm-priority-restore".into()).spawn(move || {
                std::thread::sleep(restore_after);
                // A process that already exited fails to open: nothing to do.
                let _ = with_process(pid, |h| unsafe { SetPriorityClass(h, initial) });
            });
        }
        lowered
    }
}

/// `child_process.spawn` + wait for the report scans (`tokscaleProcess.js`):
/// like [`Command::output`], with the child's priority lowered.
pub fn output_lowered(cmd: &mut Command) -> std::io::Result<std::process::Output> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let child = cmd.spawn()?;
    lower_subprocess_priority(child.id());
    child.wait_with_output()
}

/// Run `cmd` to completion with stdin closed, a deadline and cancellation.
/// `kill_tree` starts the child in its own process group (Unix) / kills the
/// whole tree (Windows) so helpers such as `amp` die with it.
pub fn run(cmd: Command, timeout: Duration, cancel: &CancelToken, kill_tree: bool) -> Result<ProcessOutput, RunError> {
    run_observed(cmd, timeout, cancel, kill_tree, &mut |_| {})
}

/// [`run`], reporting the child's pid once it started (the Antigravity sync
/// needs it to recognise its own orphaned lock). The child runs below normal
/// priority for its first seconds ([`lower_subprocess_priority`]).
pub fn run_observed(
    mut cmd: Command,
    timeout: Duration,
    cancel: &CancelToken,
    kill_tree: bool,
    on_spawn: &mut dyn FnMut(u32),
) -> Result<ProcessOutput, RunError> {
    if cancel.is_cancelled() {
        return Err(RunError::Cancelled);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    if kill_tree {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(RunError::Spawn)?;
    lower_subprocess_priority(child.id());
    on_spawn(child.id());
    let stdout = child.stdout.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = s.read_to_end(&mut buf);
            buf
        })
    });
    let stderr = child.stderr.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                match s.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let room = MAX_STDERR.saturating_sub(buf.len());
                        buf.extend_from_slice(&chunk[..n.min(room)]);
                    }
                }
            }
            buf
        })
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(_) => break None,
        }
        if cancel.is_cancelled() {
            terminate(&mut child, kill_tree);
            join_quietly(stdout, stderr);
            return Err(RunError::Cancelled);
        }
        if Instant::now() >= deadline {
            terminate(&mut child, kill_tree);
            join_quietly(stdout, stderr);
            return Err(RunError::Timeout(timeout));
        }
        std::thread::sleep(POLL);
    };
    let stdout = stdout.and_then(|h| h.join().ok()).unwrap_or_default();
    let stderr = stderr.and_then(|h| h.join().ok()).unwrap_or_default();
    Ok(ProcessOutput {
        code: status.and_then(|s| s.code()),
        stdout,
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

fn join_quietly(stdout: Option<std::thread::JoinHandle<Vec<u8>>>, stderr: Option<std::thread::JoinHandle<Vec<u8>>>) {
    // A grandchild may keep the pipes open after the tree kill; don't block on
    // it. The reader threads end when the last writer exits.
    drop(stdout);
    drop(stderr);
}

fn terminate(child: &mut Child, kill_tree: bool) {
    #[cfg(unix)]
    if kill_tree {
        let pgid = child.id() as i32;
        // SAFETY: plain syscalls on a process group we created.
        unsafe {
            libc::kill(-pgid, libc::SIGTERM);
        }
        let until = Instant::now() + KILL_GRACE;
        while Instant::now() < until {
            if let Ok(Some(_)) = child.try_wait() {
                unsafe {
                    libc::kill(-pgid, libc::SIGKILL);
                }
                return;
            }
            std::thread::sleep(POLL);
        }
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
        let _ = child.wait();
        return;
    }
    #[cfg(windows)]
    if kill_tree {
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = kill_tree;
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn captures_output_and_exit_code() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "echo out; echo err >&2; exit 3"]);
        let out = run(cmd, Duration::from_secs(5), &CancelToken::new(), false).unwrap();
        assert_eq!(out.code, Some(3));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "out");
        assert_eq!(out.stderr.trim(), "err");
    }

    #[test]
    fn times_out_and_kills_tree() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "sleep 30 & sleep 30"]);
        let start = Instant::now();
        let err = run(cmd, Duration::from_millis(200), &CancelToken::new(), true).unwrap_err();
        assert!(matches!(err, RunError::Timeout(_)));
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn cancellation_stops_the_child() {
        let token = CancelToken::new();
        let t2 = token.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            t2.cancel();
        });
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "sleep 30"]);
        let err = run(cmd, Duration::from_secs(20), &token, false).unwrap_err();
        assert!(matches!(err, RunError::Cancelled));
    }
}
