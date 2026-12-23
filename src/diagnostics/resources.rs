//! `processMetricsSnapshot()` for this app. Upstream groups Electron's
//! processes (browser / tab / gpu / utility); the rewrite is one native
//! process, reported as the `browser` (main) group, the rest empty.
//! CPU is the process's user+system time over the sample interval.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::js::{num, to_fixed};

/// (user + system CPU seconds).
#[cfg(unix)]
fn cpu_seconds() -> Option<f64> {
    let mut u: libc::rusage = unsafe { std::mem::zeroed() };
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut u) } != 0 {
        return None;
    }
    let t = |tv: libc::timeval| tv.tv_sec as f64 + tv.tv_usec as f64 / 1e6;
    Some(t(u.ru_utime) + t(u.ru_stime))
}

#[cfg(not(unix))]
fn cpu_seconds() -> Option<f64> {
    None
}

/// Peak resident bytes (`ru_maxrss`: bytes on macOS, KiB on Linux).
#[cfg(unix)]
fn peak_bytes() -> Option<f64> {
    let mut u: libc::rusage = unsafe { std::mem::zeroed() };
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut u) } != 0 {
        return None;
    }
    let v = u.ru_maxrss as f64;
    Some(if cfg!(target_os = "macos") { v } else { v * 1024.0 })
}

#[cfg(not(unix))]
fn peak_bytes() -> Option<f64> {
    None
}

/// Current resident bytes.
#[cfg(target_os = "macos")]
fn resident_bytes() -> Option<f64> {
    let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_taskinfo>() as i32;
    let read = unsafe {
        libc::proc_pidinfo(libc::getpid(), libc::PROC_PIDTASKINFO, 0, (&raw mut info).cast::<libc::c_void>(), size)
    };
    (read == size).then_some(info.pti_resident_size as f64)
}

#[cfg(target_os = "linux")]
fn resident_bytes() -> Option<f64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: f64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    Some(pages * unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as f64)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn resident_bytes() -> Option<f64> {
    None
}

#[cfg(target_os = "macos")]
fn sysctl_u64(name: &str) -> Option<u64> {
    let name = std::ffi::CString::new(name).ok()?;
    let mut value: u64 = 0;
    let mut len = std::mem::size_of::<u64>();
    let ok = unsafe {
        libc::sysctlbyname(name.as_ptr(), (&raw mut value).cast::<libc::c_void>(), &mut len, std::ptr::null_mut(), 0)
    };
    // 4-byte values land in the low half (little endian).
    (ok == 0).then_some(if len == 4 { value & 0xffff_ffff } else { value })
}

/// `os.totalmem()` / `os.freemem()`.
#[cfg(target_os = "macos")]
fn system_memory() -> (Option<f64>, Option<f64>) {
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as f64;
    let free = sysctl_u64("vm.page_free_count").map(|p| p as f64 * page);
    (sysctl_u64("hw.memsize").map(|v| v as f64), free)
}

#[cfg(target_os = "linux")]
fn system_memory() -> (Option<f64>, Option<f64>) {
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as f64;
    let total = unsafe { libc::sysconf(libc::_SC_PHYS_PAGES) } as f64 * page;
    let free = unsafe { libc::sysconf(libc::_SC_AVPHYS_PAGES) } as f64 * page;
    (Some(total), Some(free))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn system_memory() -> (Option<f64>, Option<f64>) {
    (None, None)
}

fn round_mb(bytes: Option<f64>) -> Value {
    bytes.filter(|b| b.is_finite() && *b > 0.0).map_or(Value::Null, |b| num(to_fixed(b / (1024.0 * 1024.0), 1)))
}

fn group(count: u32, working: f64, peak: f64, cpu: f64) -> Value {
    json!({
        "count": count,
        "workingSetMb": num(to_fixed(working, 1)),
        "peakWorkingSetMaxMb": num(to_fixed(peak, 1)),
        "cpuPercent": num(to_fixed(cpu, 1)),
    })
}

/// Prime, wait `interval`, sample (`getAppMetrics()` twice).
pub fn sample(interval: Duration) -> Value {
    let started = Instant::now();
    let cpu_before = cpu_seconds();
    std::thread::sleep(interval);
    let elapsed = started.elapsed().as_secs_f64();
    let cpu = match (cpu_before, cpu_seconds()) {
        (Some(a), Some(b)) if elapsed > 0.0 => ((b - a) / elapsed * 100.0).max(0.0),
        _ => 0.0,
    };
    let mb = |b: Option<f64>| b.unwrap_or(0.0) / (1024.0 * 1024.0);
    let working = mb(resident_bytes());
    let peak = mb(peak_bytes());
    let (total, free) = system_memory();
    let browser = group(1, working, peak, cpu);
    let empty = group(0, 0.0, 0.0, 0.0);
    json!({
        "capturedAt": super::js::iso(chrono::Utc::now().timestamp_millis()),
        "resourceSnapshotScope": "electron-widget",
        "resourceSampleKind": "interval",
        "cpuSampleDurationMs": (elapsed * 1000.0).round() as u64,
        "privateMemorySupported": false,
        "systemTotalMemoryMb": round_mb(total),
        "systemFreeMemoryMb": round_mb(free),
        "processCount": 1,
        "aggregateWorkingSetMb": num(to_fixed(working, 1)),
        "aggregateCpuPercent": num(to_fixed(cpu, 1)),
        "processGroups": { "browser": browser, "tab": empty, "gpu": empty, "utility": empty, "other": empty },
    })
}

/// `os.release()`
#[cfg(unix)]
fn os_release() -> String {
    let mut u: libc::utsname = unsafe { std::mem::zeroed() };
    if unsafe { libc::uname(&mut u) } != 0 {
        return String::new();
    }
    unsafe { std::ffi::CStr::from_ptr(u.release.as_ptr()) }.to_string_lossy().into_owned()
}

#[cfg(not(unix))]
fn os_release() -> String {
    String::new()
}

/// `diagnosticOsInfo(device, platform)`
pub fn os_info(device: &Value, platform: &str) -> (String, String) {
    let field =
        |k: &str| device.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let name = field("osName").unwrap_or_else(|| match platform {
        "darwin" => "macOS".into(),
        "win32" => "Windows".into(),
        p => p.into(),
    });
    (name, field("osVersion").unwrap_or_else(os_release))
}

/// `Math.round(process.uptime())`
#[cfg(target_os = "macos")]
pub fn uptime_seconds() -> Option<u64> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    let read = unsafe {
        libc::proc_pidinfo(libc::getpid(), libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast::<libc::c_void>(), size)
    };
    if read != size {
        return None;
    }
    let start = info.pbi_start_tvsec as f64 + info.pbi_start_tvusec as f64 / 1e6;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs_f64();
    Some((now - start).max(0.0).round() as u64)
}

#[cfg(not(target_os = "macos"))]
pub fn uptime_seconds() -> Option<u64> {
    None
}

/// `app.isPackaged`: running from an app bundle / installed location.
pub fn packaged() -> bool {
    std::env::current_exe().is_ok_and(|p| {
        let s = p.to_string_lossy();
        !s.contains("/target/")
            && !s.contains("\\target\\")
            && (s.contains(".app/Contents/MacOS/") || cfg!(not(target_os = "macos")))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn sample_reports_this_process() {
        let r = sample(Duration::from_millis(20));
        assert_eq!(r["processCount"], 1);
        assert_eq!(r["processGroups"]["browser"]["count"], 1);
        assert!(r["cpuSampleDurationMs"].as_u64().unwrap() >= 20);
        if cfg!(target_os = "macos") {
            assert!(r["aggregateWorkingSetMb"].as_f64().unwrap() > 0.0);
            assert!(r["systemTotalMemoryMb"].as_f64().unwrap() > 0.0);
            assert!(uptime_seconds().is_some());
        }
        let (name, _) = os_info(&json!({}), "darwin");
        assert_eq!(name, "macOS");
    }
}
