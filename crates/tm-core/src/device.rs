//! Devices: identity of this machine and how a device is presented.
//!
//! Ports upstream `src/shared/deviceKind.js`, `deviceHardware.js`,
//! `osVersion.js`, the device fields of `collector.js` (the local device
//! record) and the renderer's `deviceBreakdown.js` / `deviceIcons.js` /
//! `osIconFor` / `relativeAgeLabel`.
//!
//! Detection shells out (`system_profiler`, `sysctl`, `sw_vers`, `reg.exe`,
//! `hostname`) and is slow, so callers should run [`LocalDevice::detect`] off
//! the UI thread. Everything else here is pure.

use std::process::Command;

use crate::l10n::tr;
use crate::usage::Period;

/// Key of the remainder of a period's tokens not attributed to any client.
pub const UNATTRIBUTED_KEY: &str = "__unattributed";

/// `deviceAccent` / `deviceStaleColor` in `renderer/app.js`.
pub const DEVICE_ACCENT: u32 = 0x73bdf5;
pub const DEVICE_STALE_COLOR: u32 = 0x8c97a7;

// ---------------------------------------------------------------- kind

/// `DEVICE_KINDS` (`deviceKind.js`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeviceKind {
    #[default]
    Computer,
    Server,
    Cloud,
    Linux,
    Desktop,
    Laptop,
    Mini,
    Workstation,
}

impl DeviceKind {
    pub const ALL: [DeviceKind; 8] = [
        DeviceKind::Computer,
        DeviceKind::Server,
        DeviceKind::Cloud,
        DeviceKind::Linux,
        DeviceKind::Desktop,
        DeviceKind::Laptop,
        DeviceKind::Mini,
        DeviceKind::Workstation,
    ];

    pub fn id(self) -> &'static str {
        match self {
            DeviceKind::Computer => "computer",
            DeviceKind::Server => "server",
            DeviceKind::Cloud => "cloud",
            DeviceKind::Linux => "linux",
            DeviceKind::Desktop => "desktop",
            DeviceKind::Laptop => "laptop",
            DeviceKind::Mini => "mini",
            DeviceKind::Workstation => "workstation",
        }
    }

    /// `normalizeDeviceKind`: unknown values are a generic computer.
    pub fn normalize(value: &str) -> DeviceKind {
        DeviceKind::ALL.into_iter().find(|k| k.id() == value).unwrap_or(DeviceKind::Computer)
    }

    /// `deviceIconKind`: a generic computer draws the desktop icon.
    pub fn icon_kind(self) -> DeviceKind {
        if self == DeviceKind::Computer { DeviceKind::Desktop } else { self }
    }

    /// Asset path of `.device-kind-<kind>`'s mask.
    pub fn icon_path(self) -> &'static str {
        match self.icon_kind() {
            DeviceKind::Laptop => "icons/ui/devices/laptop.svg",
            DeviceKind::Mini => "icons/ui/devices/mini.svg",
            DeviceKind::Workstation => "icons/ui/devices/workstation.svg",
            DeviceKind::Server => "icons/ui/devices/server.svg",
            DeviceKind::Cloud => "icons/ui/devices/cloud.svg",
            DeviceKind::Linux => "icons/brands/os-linux.svg",
            _ => "icons/ui/views/device.svg",
        }
    }

    /// `devices.kind.*`
    pub fn label(self) -> String {
        let (key, english) = match self {
            DeviceKind::Linux => ("devices.kind.linux", "Linux/WSL"),
            DeviceKind::Computer => ("devices.kind.computer", "Computer"),
            DeviceKind::Desktop => ("devices.kind.desktop", "Desktop"),
            DeviceKind::Laptop => ("devices.kind.laptop", "Laptop"),
            DeviceKind::Mini => ("devices.kind.mini", "Mini PC"),
            DeviceKind::Workstation => ("devices.kind.workstation", "Workstation"),
            DeviceKind::Server => ("devices.kind.server", "Server"),
            DeviceKind::Cloud => ("devices.kind.cloud", "Cloud VM"),
        };
        tr(key, english, &[])
    }
}

/// `chassisKind`: SMBIOS chassis types (Windows CIM and Linux DMI).
pub fn chassis_kind(types: &[i64]) -> DeviceKind {
    if types.iter().any(|t| [8, 9, 10, 14, 30, 31, 32].contains(t)) {
        DeviceKind::Laptop
    } else if types.iter().any(|t| [23, 28, 29].contains(t)) {
        DeviceKind::Server
    } else if types.iter().any(|t| [3, 4, 5, 6, 7, 13, 15, 16, 24].contains(t)) {
        DeviceKind::Desktop
    } else {
        DeviceKind::Computer
    }
}

/// The macOS branch of `detectDeviceKind`, from `machine_name` (or, as a
/// fallback, `hw.model`, which reads e.g. `MacBookPro16,1` on Intel Macs).
pub fn mac_kind(machine: &str) -> Option<DeviceKind> {
    let name = machine.to_lowercase();
    if name.contains("macbook") {
        Some(DeviceKind::Laptop)
    } else if name.contains("mac mini") || name.contains("macmini") {
        Some(DeviceKind::Mini)
    } else if name.contains("mac studio")
        || name.contains("macstudio")
        || name.contains("mac pro")
        || name.contains("macpro")
    {
        Some(DeviceKind::Workstation)
    } else if name.contains("imac") {
        Some(DeviceKind::Desktop)
    } else {
        None
    }
}

// ---------------------------------------------------------------- OS

/// The OS mark drawn for a device row (`osIconFor`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsMark {
    Apple,
    Windows,
    Linux,
}

impl OsMark {
    /// `osIconFor(platform)`; `platform` is `process.platform-arch`.
    pub fn for_platform(platform: &str) -> Option<OsMark> {
        match platform_prefix(platform).as_str() {
            "darwin" => Some(OsMark::Apple),
            "win32" => Some(OsMark::Windows),
            "linux" | "freebsd" | "openbsd" => Some(OsMark::Linux),
            _ => None,
        }
    }

    /// Brand asset (`.row-icon-os-*`).
    pub fn icon_path(self) -> &'static str {
        match self {
            OsMark::Apple => "icons/brands/os-apple.svg",
            OsMark::Windows => "icons/brands/os-windows.svg",
            OsMark::Linux => "icons/brands/os-linux.svg",
        }
    }
}

fn platform_prefix(platform: &str) -> String {
    platform.to_lowercase().split('-').next().unwrap_or("").to_string()
}

/// `devicePlatformLabel`: `"macOS 26.0"`, falling back to the platform name.
pub fn platform_label(platform: &str, os_name: &str, os_version: &str) -> String {
    let label = match platform_prefix(platform).as_str() {
        "darwin" => "macOS".to_string(),
        "win32" => "Windows".to_string(),
        "linux" => "Linux".to_string(),
        _ => platform.to_string(),
    };
    let name = if os_name.trim().is_empty() { label } else { os_name.trim().to_string() };
    [name, os_version.trim().to_string()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
}

fn truncate_chars(value: &str, max: usize) -> String {
    value.trim().chars().take(max).collect::<String>().trim().to_string()
}

/// `normalizeOsName` / `normalizeOsVersion`.
pub fn normalize_os_name(value: &str) -> String {
    truncate_chars(value, 64)
}
pub fn normalize_os_version(value: &str) -> String {
    truncate_chars(value, 128)
}

/// `windowsProductName`: "Windows 11" from the registry product name (which
/// still says Windows 10 on Windows 11 builds).
pub fn windows_product_name(product_name: &str, build: u32) -> String {
    let raw = normalize_os_name(product_name);
    let raw = raw.strip_prefix("Microsoft ").unwrap_or(&raw).to_string();
    let lower = raw.to_lowercase();
    if let Some(at) = lower.find("windows server ") {
        let rest = &raw[at + "windows server ".len()..];
        let year: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if year.len() == 4 {
            return format!("Windows Server {year}");
        }
    }
    if let Some(at) = lower.find("windows ") {
        let rest = &raw[at + "windows ".len()..];
        let number: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
        let number = number.trim_end_matches('.');
        if !number.is_empty() && number.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            if number == "10" && build >= 22000 {
                return "Windows 11".into();
            }
            return format!("Windows {number}");
        }
    }
    "Windows".into()
}

/// `registryValues`: `name  REG_SZ  value` lines, names lowercased.
pub fn registry_values(output: &str) -> Vec<(String, String)> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let name = parts.next()?;
            let kind = parts.next()?;
            if !kind.to_uppercase().starts_with("REG_") {
                return None;
            }
            let rest = line.split_once(kind)?.1.trim();
            Some((name.to_lowercase(), rest.to_string()))
        })
        .collect()
}

/// `unquoteOsReleaseValue`.
fn unquote_os_release(value: &str) -> String {
    let raw = value.trim();
    if raw.len() >= 2 && raw.starts_with('\'') && raw.ends_with('\'') {
        return raw[1..raw.len() - 1].to_string();
    }
    if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        let inner = &raw[1..raw.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\\' && chars.peek().is_some_and(|n| matches!(n, '"' | '\\' | '$' | '`')) {
                out.push(chars.next().unwrap());
            } else {
                out.push(c);
            }
        }
        return out;
    }
    raw.to_string()
}

/// `parseOsRelease`: `KEY=value` lines of `/etc/os-release`.
pub fn parse_os_release(output: &str) -> Vec<(String, String)> {
    output
        .lines()
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            let valid = key.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                && key.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
            valid.then(|| (key.to_string(), unquote_os_release(value)))
        })
        .collect()
}

/// The Linux branch of `detectOsInfo`, from `/etc/os-release` and the kernel
/// release.
pub fn linux_os_info(os_release: &str, kernel: &str) -> (String, String) {
    let values = parse_os_release(os_release);
    let get = |key: &str| values.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str()).unwrap_or("");
    let name = normalize_os_name(get("NAME"));
    let kernel = normalize_os_version(kernel);
    if !name.is_empty() {
        let pretty = normalize_os_version(get("PRETTY_NAME"));
        let pretty_version = if pretty.to_lowercase().starts_with(&name.to_lowercase()) {
            pretty[name.len()..].trim().to_string()
        } else {
            String::new()
        };
        let distro = normalize_os_version(if !pretty_version.is_empty() {
            &pretty_version
        } else if !get("VERSION_ID").is_empty() {
            get("VERSION_ID")
        } else {
            get("VERSION")
        });
        let version = if !distro.is_empty() {
            distro
        } else if !kernel.is_empty() {
            format!("kernel {kernel}")
        } else {
            String::new()
        };
        return (name, version);
    }
    ("Linux".into(), if kernel.is_empty() { String::new() } else { format!("kernel {kernel}") })
}

// ---------------------------------------------------------------- labels

/// `relativeAgeLabel` for an age in milliseconds.
pub fn relative_age_label(age_ms: i64) -> String {
    let diff = age_ms.max(0);
    if diff < 45_000 {
        return tr("settings.age.justNow", "just now", &[]);
    }
    let minutes = (diff as f64 / 60_000.0).round() as i64;
    if minutes < 60 {
        return tr("settings.age.minutesAgo", "{minutes}m ago", &[("minutes", &minutes.to_string())]);
    }
    let hours = (minutes as f64 / 60.0).round() as i64;
    if hours < 24 {
        tr("settings.age.hoursAgo", "{hours}h ago", &[("hours", &hours.to_string())])
    } else {
        let days = (hours as f64 / 24.0).round() as i64;
        tr("settings.age.daysAgo", "{days}d ago", &[("days", &days.to_string())])
    }
}

/// `deviceRuntimeLabel`.
pub fn runtime_label(runtime: &str) -> String {
    match runtime {
        "electron-widget" => tr("devices.runtime.widget", "Widget", &[]),
        "headless-agent" => tr("devices.runtime.agent", "Agent", &[]),
        other => other.to_string(),
    }
}

/// `defaultDeviceId` (`shared/config.js`): the hostname as a slug.
pub fn default_device_id(hostname: &str) -> String {
    let lower = hostname.to_lowercase();
    let mut out = String::with_capacity(lower.len());
    let mut in_run = false;
    for c in lower.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' {
            out.push(c);
            in_run = false;
        } else if !in_run {
            out.push('-');
            in_run = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() { "device".into() } else { trimmed.to_string() }
}

/// Upstream `formatCompact` (`1.2K`, `3.4M`, or `1.23万` with localized units).
pub fn compact_tokens(value: u64) -> String {
    crate::compact::format(value as f64)
}

// ---------------------------------------------------------------- records

/// One device's usage for a period (`device.periods[period]`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DevicePeriod {
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub unpriced_tokens: u64,
    /// Client id → tokens.
    pub clients: Vec<(String, u64)>,
    /// Client id → model → tokens.
    pub client_models: Vec<(String, Vec<(String, u64)>)>,
    /// `inputTokens` (prompt incl. cache), when the source reports it.
    pub input_tokens: Option<u64>,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub unclassified_tokens: u64,
    /// `capabilities.tokenComponents`
    pub token_components: bool,
}

impl DevicePeriod {
    /// Whether the period carries token components (`dashboard.js`
    /// `machineUsageHtml`: `capabilities.tokenComponents`, `inputTokens`, or
    /// any cache / output count).
    pub fn has_token_components(&self) -> bool {
        self.token_components
            || self.input_tokens.is_some()
            || self.cache_read_tokens > 0
            || self.cache_write_tokens > 0
            || self.output_tokens > 0
    }

    pub fn from_period(period: &Period) -> Self {
        DevicePeriod {
            total_tokens: period.totals.tokens,
            cost_usd: period.totals.cost_usd,
            unpriced_tokens: period.totals.unpriced,
            clients: period.clients.iter().map(|(k, t)| (k.clone(), t.tokens)).collect(),
            client_models: period
                .client_models
                .iter()
                .map(|(k, models)| (k.clone(), models.iter().map(|(m, t)| (m.clone(), t.tokens)).collect()))
                .collect(),
            input_tokens: None,
            cache_read_tokens: period.totals.cache_read,
            cache_write_tokens: period.totals.cache_write,
            output_tokens: period.totals.output,
            unclassified_tokens: 0,
            // The local scan reports cache and output components.
            token_components: true,
        }
    }
}

/// One synced device (the local machine today; the Hub's list in M6).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeviceRecord {
    pub device_id: String,
    pub display_name: String,
    pub hostname: String,
    /// `process.platform-arch`, e.g. `darwin-arm64`.
    pub platform: String,
    pub os_name: String,
    pub os_version: String,
    pub kind: DeviceKind,
    pub agent_version: String,
    pub agent_runtime: String,
    pub updated_at_ms: Option<i64>,
    pub stale: bool,
    pub period: DevicePeriod,
}

impl DeviceRecord {
    /// `deviceLabel`: first nonblank display name, device id or hostname.
    pub fn label(&self) -> String {
        [&self.display_name, &self.device_id, &self.hostname]
            .into_iter()
            .map(|s| s.trim())
            .find(|s| !s.is_empty())
            .unwrap_or("device")
            .to_string()
    }

    /// The `.device-meta` line parts: OS, runtime + version, sync age.
    pub fn meta_parts(&self, now_ms: i64) -> Vec<String> {
        let runtime = runtime_label(&self.agent_runtime);
        let version = if self.agent_version.is_empty() {
            runtime
        } else if runtime.is_empty() {
            format!("v{}", self.agent_version)
        } else {
            format!("{runtime} v{}", self.agent_version)
        };
        let synced = self
            .updated_at_ms
            .map(|at| tr("devices.synced", "Synced {age}", &[("age", &relative_age_label(now_ms - at))]))
            .unwrap_or_default();
        [platform_label(&self.platform, &self.os_name, &self.os_version), version, synced]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect()
    }
}

/// One tool in a device's accordion (`deviceBreakdownForPeriod`).
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceTool {
    /// Client id, or [`UNATTRIBUTED_KEY`].
    pub client: String,
    pub value: u64,
    pub percent: f64,
    /// Models by tokens, largest first.
    pub models: Vec<(String, u64)>,
}

/// `deviceBreakdownForPeriod`: tools with usage, largest first, plus the
/// unattributed remainder. `label` resolves a client id for the name tie-break.
pub fn device_breakdown(period: &DevicePeriod, label: impl Fn(&str) -> String) -> Vec<DeviceTool> {
    let total = period.total_tokens;
    let mut entries: Vec<(String, u64)> = period.clients.iter().filter(|(_, v)| *v > 0).cloned().collect();
    let attributed: u64 = entries.iter().map(|(_, v)| v).sum();
    if total > attributed {
        entries.push((UNATTRIBUTED_KEY.to_string(), total - attributed));
    }
    let mut tools: Vec<(String, DeviceTool)> = entries
        .into_iter()
        .map(|(client, value)| {
            let mut models: Vec<(String, u64)> = period
                .client_models
                .iter()
                .find(|(c, _)| *c == client)
                .map(|(_, m)| m.iter().filter(|(_, v)| *v > 0).cloned().collect())
                .unwrap_or_default();
            models.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            let percent = if total > 0 { value as f64 / total as f64 * 100.0 } else { 0.0 };
            (label(&client), DeviceTool { client, value, percent, models })
        })
        .collect();
    tools.sort_by(|a, b| b.1.value.cmp(&a.1.value).then(a.0.cmp(&b.0)));
    tools.into_iter().map(|(_, t)| t).collect()
}

/// `deviceRowsForPeriod` order: most tokens first (stable).
pub fn sort_devices(devices: &mut [DeviceRecord]) {
    devices.sort_by_key(|a| std::cmp::Reverse(a.period.total_tokens));
}

// ---------------------------------------------------------------- detection

/// What this machine reports about itself (the identity half of the
/// collector's device summary).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LocalDevice {
    pub hostname: String,
    pub platform: String,
    pub os_name: String,
    pub os_version: String,
    pub kind: DeviceKind,
}

impl LocalDevice {
    /// Detects hostname, platform, OS and hardware kind. Blocking (runs a few
    /// short commands); call it off the UI thread and cache the result.
    pub fn detect() -> LocalDevice {
        let (os_name, os_version) = detect_os_info();
        LocalDevice {
            hostname: detect_hostname(),
            platform: format!("{}-{}", node_platform(), node_arch()),
            os_name,
            os_version,
            kind: detect_device_kind(),
        }
    }

    /// A record for this device, with `device_id` from settings (or the
    /// hostname slug when settings carry none).
    pub fn record(&self, device_id: Option<&str>) -> DeviceRecord {
        let device_id = device_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| default_device_id(&self.hostname));
        DeviceRecord {
            device_id,
            hostname: self.hostname.clone(),
            platform: self.platform.clone(),
            os_name: self.os_name.clone(),
            os_version: self.os_version.clone(),
            kind: self.kind,
            ..DeviceRecord::default()
        }
    }
}

/// `process.platform`.
pub fn node_platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

/// `process.arch`.
pub fn node_arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        "x86" => "ia32",
        other => other,
    }
}

fn run(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).stdin(std::process::Stdio::null()).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// `os.hostname()`.
fn detect_hostname() -> String {
    run("hostname", &[])
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .unwrap_or_default()
}

/// `detectOsInfo`.
fn detect_os_info() -> (String, String) {
    match node_platform() {
        "darwin" => (
            "macOS".into(),
            run("/usr/bin/sw_vers", &["-productVersion"]).map(|v| normalize_os_version(&v)).unwrap_or_default(),
        ),
        "win32" => {
            let values = run("reg.exe", &["query", r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion"])
                .map(|o| registry_values(&o))
                .unwrap_or_default();
            let get = |k: &str| values.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or_default();
            let build_text = [get("currentbuildnumber"), get("currentbuild")]
                .into_iter()
                .find(|s| !s.is_empty())
                .unwrap_or_default();
            let build: u32 = build_text.parse().unwrap_or(0);
            let name = windows_product_name(&get("productname"), build);
            let display = normalize_os_version(
                &[get("displayversion"), get("releaseid")].into_iter().find(|s| !s.is_empty()).unwrap_or_default(),
            );
            let version = if !display.is_empty() {
                display
            } else if build > 0 {
                format!("build {build}")
            } else {
                String::new()
            };
            (name, version)
        }
        "linux" => {
            let release = ["/etc/os-release", "/usr/lib/os-release"]
                .iter()
                .find_map(|p| std::fs::read_to_string(p).ok())
                .unwrap_or_default();
            linux_os_info(&release, &run("uname", &["-r"]).unwrap_or_default())
        }
        other => (other.to_string(), run("uname", &["-r"]).unwrap_or_default()),
    }
}

/// `detectDeviceKind`.
fn detect_device_kind() -> DeviceKind {
    match node_platform() {
        "darwin" => {
            // machine_name stays human-readable on Apple Silicon, unlike hw.model.
            let machine = run("/usr/sbin/system_profiler", &["SPHardwareDataType", "-json"])
                .and_then(|json| serde_json::from_str::<serde_json::Value>(&json).ok())
                .and_then(|v| v["SPHardwareDataType"][0]["machine_name"].as_str().map(String::from));
            machine
                .as_deref()
                .and_then(mac_kind)
                .or_else(|| run("/usr/sbin/sysctl", &["-n", "hw.model"]).as_deref().and_then(mac_kind))
                .unwrap_or(DeviceKind::Computer)
        }
        "win32" => run(
            "powershell.exe",
            &[
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Get-CimInstance Win32_SystemEnclosure | ForEach-Object { $_.ChassisTypes }",
            ],
        )
        .map(|o| chassis_kind(&o.split_whitespace().filter_map(|t| t.parse().ok()).collect::<Vec<_>>()))
        .unwrap_or(DeviceKind::Computer),
        "linux" => {
            let kernel = run("uname", &["-r"]).unwrap_or_default().to_lowercase();
            if kernel.contains("microsoft") || kernel.contains("wsl") {
                return DeviceKind::Linux;
            }
            let chassis =
                std::fs::read_to_string("/sys/class/dmi/id/chassis_type").ok().and_then(|s| s.trim().parse().ok());
            match chassis.map(|c| chassis_kind(&[c])) {
                Some(DeviceKind::Computer) | None => DeviceKind::Linux,
                Some(kind) => kind,
            }
        }
        _ => DeviceKind::Computer,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_normalize_and_pick_icons() {
        assert_eq!(DeviceKind::normalize("mini"), DeviceKind::Mini);
        assert_eq!(DeviceKind::normalize("toaster"), DeviceKind::Computer);
        assert_eq!(DeviceKind::Computer.icon_kind(), DeviceKind::Desktop);
        assert_eq!(DeviceKind::Computer.icon_path(), "icons/ui/views/device.svg");
        assert_eq!(DeviceKind::Laptop.icon_path(), "icons/ui/devices/laptop.svg");
        assert_eq!(DeviceKind::Cloud.label(), "Cloud VM");
    }

    #[test]
    fn chassis_and_mac_kinds() {
        assert_eq!(chassis_kind(&[3, 10]), DeviceKind::Laptop);
        assert_eq!(chassis_kind(&[23]), DeviceKind::Server);
        assert_eq!(chassis_kind(&[3]), DeviceKind::Desktop);
        assert_eq!(chassis_kind(&[2]), DeviceKind::Computer);
        assert_eq!(mac_kind("MacBook Pro"), Some(DeviceKind::Laptop));
        assert_eq!(mac_kind("Mac mini"), Some(DeviceKind::Mini));
        assert_eq!(mac_kind("Mac Studio"), Some(DeviceKind::Workstation));
        assert_eq!(mac_kind("iMac"), Some(DeviceKind::Desktop));
        assert_eq!(mac_kind("MacBookPro16,1"), Some(DeviceKind::Laptop));
        assert_eq!(mac_kind("Mac14,2"), None);
    }

    #[test]
    fn os_marks_and_labels() {
        assert_eq!(OsMark::for_platform("darwin-arm64"), Some(OsMark::Apple));
        assert_eq!(OsMark::for_platform("win32-x64"), Some(OsMark::Windows));
        assert_eq!(OsMark::for_platform("freebsd"), Some(OsMark::Linux));
        assert_eq!(OsMark::for_platform("aix"), None);
        assert_eq!(platform_label("darwin-arm64", "macOS", "26.0"), "macOS 26.0");
        assert_eq!(platform_label("win32-x64", "", ""), "Windows");
        assert_eq!(platform_label("linux-x64", "Ubuntu", "24.04 LTS"), "Ubuntu 24.04 LTS");
    }

    #[test]
    fn windows_names() {
        assert_eq!(windows_product_name("Windows 10 Pro", 22631), "Windows 11");
        assert_eq!(windows_product_name("Windows 10 Pro", 19045), "Windows 10");
        assert_eq!(windows_product_name("Microsoft Windows Server 2022 Datacenter", 20348), "Windows Server 2022");
        assert_eq!(windows_product_name("", 0), "Windows");
        let values =
            registry_values("    ProductName    REG_SZ    Windows 10 Pro\n    DisplayVersion    REG_SZ    25H2\n");
        assert_eq!(values[0], ("productname".into(), "Windows 10 Pro".into()));
        assert_eq!(values[1], ("displayversion".into(), "25H2".into()));
    }

    #[test]
    fn linux_os_release() {
        let release = "NAME=\"Ubuntu\"\nVERSION_ID=\"24.04\"\nPRETTY_NAME=\"Ubuntu 24.04.1 LTS\"\n";
        assert_eq!(linux_os_info(release, "6.8.0"), ("Ubuntu".into(), "24.04.1 LTS".into()));
        assert_eq!(
            linux_os_info("NAME=Arch Linux\nPRETTY_NAME=\"Arch Linux\"\n", "6.9"),
            ("Arch Linux".into(), "kernel 6.9".into())
        );
        assert_eq!(linux_os_info("", "6.9"), ("Linux".into(), "kernel 6.9".into()));
    }

    #[test]
    fn ages_runtimes_and_ids() {
        assert_eq!(relative_age_label(10_000), "just now");
        assert_eq!(relative_age_label(5 * 60_000), "5m ago");
        assert_eq!(relative_age_label(3 * 3_600_000), "3h ago");
        assert_eq!(relative_age_label(50 * 3_600_000), "2d ago");
        assert_eq!(runtime_label("electron-widget"), "Widget");
        assert_eq!(runtime_label("headless-agent"), "Agent");
        assert_eq!(default_device_id("flowerdeMacBook-Pro.local"), "flowerdemacbook-pro-local");
        assert_eq!(default_device_id("..."), "device");
    }

    #[test]
    fn compact() {
        assert_eq!(compact_tokens(999), "999");
        assert_eq!(compact_tokens(1_000), "1K");
        assert_eq!(compact_tokens(121_600_000), "121.6M");
        assert_eq!(compact_tokens(38_400_000), "38.4M");
        assert_eq!(compact_tokens(1_383_268_511), "1.4B");
        assert_eq!(compact_tokens(999_960), "1M");
    }

    #[test]
    fn breakdown_sorts_and_adds_unattributed() {
        let period = DevicePeriod {
            total_tokens: 1000,
            clients: vec![("codex".into(), 300), ("cursor".into(), 600), ("idle".into(), 0)],
            client_models: vec![("codex".into(), vec![("b".into(), 100), ("a".into(), 100), ("c".into(), 100)])],
            ..Default::default()
        };
        let tools = device_breakdown(&period, |c| c.to_string());
        assert_eq!(tools.iter().map(|t| t.client.as_str()).collect::<Vec<_>>(), ["cursor", "codex", UNATTRIBUTED_KEY]);
        assert_eq!(tools[1].models.iter().map(|m| m.0.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
        assert!((tools[0].percent - 60.0).abs() < 1e-9);
        assert_eq!(tools[2].value, 100);
    }

    #[test]
    fn record_label_and_meta() {
        let mut record = LocalDevice {
            hostname: "Mac.local".into(),
            platform: "darwin-arm64".into(),
            os_name: "macOS".into(),
            os_version: "26.0".into(),
            kind: DeviceKind::Laptop,
        }
        .record(None);
        assert_eq!(record.label(), "mac-local");
        record.display_name = "MacBook Pro".into();
        assert_eq!(record.label(), "MacBook Pro");
        record.agent_runtime = "electron-widget".into();
        record.agent_version = "0.1.0".into();
        record.updated_at_ms = Some(1_000);
        assert_eq!(record.meta_parts(2_000), ["macOS 26.0", "Widget v0.1.0", "Synced just now"]);
    }
}
