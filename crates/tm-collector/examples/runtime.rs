//! Run the resident collector against the real scanner and print each tick.
//!
//! `cargo run -p tm-collector --example runtime -- [seconds] [mode]`
//!
//! Env: `TM_ANCHOR_DIR` (default: a temp dir, never the app's data dir),
//! `TM_VERIFY=1` re-runs a full scan after every delta tick and compares
//! totals and native ranges, `TM_INTERVAL_MS` overrides the loop interval,
//! `TM_HOOKS=1` adds the project-root and session-archive hooks (the archive
//! lives in the anchor dir, seeded read-only from `TM_ARCHIVE_SEED`'s
//! `session-usage-archive.sqlite` when set), `TM_HISTORY=1` reconciles History.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tm_collector::delta::{TickCalendar, full_scan};
use tm_collector::hooks::{ProjectRootHook, SessionArchiveHook};
use tm_collector::runtime::CollectorHook;
use tm_collector::runtime::{CollectorEvent, CollectorHandle, RuntimeConfig, TickKind};
use tm_collector::{CollectOptions, Tokscale};
use tm_core::ranges::{NativePastRanges, compose_native_ranges};
use tm_core::usage::Period;

fn line(p: &Period) -> String {
    format!("{:>13} tok ${:>9.2} {:>4} sess", p.totals.tokens, p.totals.cost_usd, p.sessions.len())
}

fn main() {
    let mut args = std::env::args().skip(1);
    let seconds: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(120);
    let mode = args.next().unwrap_or_else(|| "live".into());
    let tokscale = Arc::new(Tokscale::locate().expect("no tokscale scanner found"));
    let dir = std::env::var_os("TM_ANCHOR_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("tm-runtime-example"));
    let options = CollectOptions { native_ranges: true, ..CollectOptions::default() };
    let mut config = RuntimeConfig::new(options.clone(), &mode, 300_000).with_anchor_dir(Some(dir.clone()));
    config.history_enabled = std::env::var("TM_HISTORY").is_ok_and(|v| v == "1");
    let mut hooks: Vec<Arc<dyn CollectorHook>> = Vec::new();
    if std::env::var("TM_HOOKS").is_ok_and(|v| v == "1") {
        hooks.push(Arc::new(ProjectRootHook::in_data_dir(&dir)));
        let seed = std::env::var_os("TM_ARCHIVE_SEED").map(std::path::PathBuf::from);
        hooks.push(Arc::new(SessionArchiveHook::with_paths(
            tm_collector::archive::archive_path(&dir),
            seed.map(|d| d.join(tm_collector::archive::UPSTREAM_FILE_NAME)),
            &options.clients,
        )));
    }
    if let Some(ms) = std::env::var("TM_INTERVAL_MS").ok().and_then(|v| v.parse().ok()) {
        config.interval = Duration::from_millis(ms);
    }
    let verify = std::env::var("TM_VERIFY").is_ok_and(|v| v == "1");
    println!("scanner {} · anchor dir {} · mode {mode} · {seconds}s", tokscale.path().display(), dir.display());
    let handle = CollectorHandle::start(tokscale.clone(), config, hooks, None);
    let events = handle.events();
    let start = Instant::now();
    let deadline = start + Duration::from_secs(seconds);
    while Instant::now() < deadline {
        let event = match events.try_recv() {
            Ok(event) => event,
            Err(async_channel::TryRecvError::Empty) => {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            Err(_) => break,
        };
        let t = start.elapsed().as_secs_f32();
        match event {
            CollectorEvent::Preview { summary, full_scan_at } => {
                println!("[{t:7.1}s] PREVIEW (anchor of {full_scan_at:?}) today {}", line(&summary.today));
            }
            CollectorEvent::Watch(status) => println!("[{t:7.1}s] WATCH {status:?}"),
            CollectorEvent::Error { reason, message } => println!("[{t:7.1}s] ERROR {reason}: {message}"),
            CollectorEvent::History { history, full } => println!(
                "[{t:7.1}s] HISTORY {} days={} total={}",
                if full { "full" } else { "today" },
                history.daily.len(),
                history.summary.total_tokens
            ),
            CollectorEvent::Tick(report) => {
                let kind = match report.kind {
                    TickKind::Full => "FULL ",
                    TickKind::Delta => "DELTA",
                };
                let scope = if report.scanned.is_empty() { "all".to_string() } else { report.scanned.join(",") };
                println!(
                    "[{t:7.1}s] {kind} {:>6}ms reason={} scope={scope}\n           today {}\n           month {}\n           all   {}",
                    report.duration.as_millis(),
                    report.reason,
                    line(&report.summary.today),
                    line(&report.summary.month),
                    line(&report.summary.all_time)
                );
                for (kind, period) in &report.summary.ranges {
                    let archived = period.sessions.values().filter(|s| s.archived).count();
                    println!("           {:<5} {} ({archived} archived)", kind.tab_label(), line(period));
                }
                if verify && report.kind == TickKind::Delta {
                    let cal = TickCalendar::capture(&iana_zone());
                    match full_scan(&tokscale, &options, &cal) {
                        Ok(full) => {
                            let s = &report.summary;
                            let f = &full.summary;
                            let same = |a: &Period, b: &Period| {
                                a.totals.tokens == b.totals.tokens
                                    && (a.totals.cost_usd - b.totals.cost_usd).abs() < 1e-6
                                    && a.sessions.len() == b.sessions.len()
                                    && a.clients
                                        .iter()
                                        .all(|(k, v)| v.tokens == b.clients.get(k).map_or(0, |x| x.tokens))
                            };
                            println!(
                                "           verify vs fresh full scan: today {} month {} all {}  (full today {})",
                                same(&s.today, &f.today),
                                same(&s.month, &f.month),
                                same(&s.all_time, &f.all_time),
                                line(&f.today)
                            );
                            if let Some(days) = &full.days {
                                let past = NativePastRanges::from_days(days, &cal.day_key, options.week_starts_on);
                                if let Some((ranges, _)) =
                                    compose_native_ranges(&past, &f.today, &options.all_time_since)
                                {
                                    let verdicts: Vec<String> = ranges
                                        .iter()
                                        .map(|(k, p)| {
                                            format!("{} {}", k.tab_label(), s.ranges.get(k).is_some_and(|r| same(r, p)))
                                        })
                                        .collect();
                                    println!("           verify ranges: {}", verdicts.join(" "));
                                }
                            }
                        }
                        Err(e) => println!("           verify failed: {e:#}"),
                    }
                }
            }
        }
    }
    handle.stop_and_join();
    println!("stopped; anchor file exists: {}", dir.join(tm_collector::anchor::ANCHOR_FILE).is_file());
}

fn iana_zone() -> String {
    iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".into())
}
