//! Loopback fixtures shared by the Hub integration tests.
#![allow(dead_code)]

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::blocking::{Client, RequestBuilder, Response};
use serde_json::Value;
use tm_hub::{Hub, HubConfig, HubHandle};

pub struct Fixture {
    pub dir: PathBuf,
    pub handle: Option<HubHandle>,
    pub secret: String,
    pub titles: bool,
    pub client: Client,
}

pub fn temp_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tm-hub-test-{}", uuid_like()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn uuid_like() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    )
}

pub fn config(dir: &std::path::Path, secret: &str, titles: bool) -> HubConfig {
    HubConfig {
        host: "127.0.0.1".into(),
        port: 0,
        secret: secret.into(),
        data_path: dir.join("rs-hub.sqlite"),
        sync_session_titles: titles,
        ..HubConfig::default()
    }
}

impl Fixture {
    pub fn new(secret: &str, titles: bool) -> Fixture {
        Self::with_config(secret, titles, |_| {})
    }

    pub fn with_config(secret: &str, titles: bool, adjust: impl FnOnce(&mut HubConfig)) -> Fixture {
        let dir = temp_dir();
        let mut cfg = config(&dir, secret, titles);
        adjust(&mut cfg);
        let handle = Hub::start(cfg).unwrap();
        let client = Client::builder().no_proxy().timeout(None::<Duration>).build().unwrap();
        Fixture { dir, handle: Some(handle), secret: secret.into(), titles, client }
    }

    pub fn hub(&self) -> &HubHandle {
        self.handle.as_ref().unwrap()
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.hub().local_addr(), path)
    }

    pub fn auth(&self, builder: RequestBuilder) -> RequestBuilder {
        builder.header("authorization", format!("Bearer {}", self.secret))
    }

    pub fn get(&self, path: &str) -> Response {
        self.auth(self.client.get(self.url(path))).send().unwrap()
    }

    pub fn send(&self, method: &str, path: &str, body: &Value) -> Response {
        let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
        self.auth(self.client.request(method, self.url(path))).json(body).send().unwrap()
    }

    pub fn json(&self, path: &str) -> Value {
        self.get(path).json().unwrap()
    }

    pub fn device(&self) -> Value {
        self.json("/api/devices")["devices"][0].clone()
    }

    pub fn restart(&mut self, titles: bool) {
        if let Some(handle) = self.handle.take() {
            handle.stop().unwrap();
        }
        self.titles = titles;
        self.handle = Some(Hub::start(config(&self.dir, &self.secret, titles)).unwrap());
    }

    /// Every byte the Hub has on disk (database + WAL).
    pub fn disk_text(&self) -> String {
        let mut out = String::new();
        for entry in std::fs::read_dir(&self.dir).unwrap().flatten() {
            out.push_str(&String::from_utf8_lossy(&std::fs::read(entry.path()).unwrap_or_default()));
        }
        out
    }

    pub fn open_sse(&self, stream_version: Option<&str>) -> Sse {
        let mut request = self.auth(self.client.get(self.url("/api/stats/stream")));
        if let Some(version) = stream_version {
            request = request.header("x-token-monitor-stream", version);
        }
        Sse::open(request.send().unwrap())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.stop();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[derive(Debug, Clone)]
pub struct Event {
    pub event: String,
    pub data: Value,
}

/// A background SSE reader collecting `event:`/`data:` frames.
pub struct Sse {
    pub events: Arc<Mutex<Vec<Event>>>,
    pub ended: Arc<Mutex<bool>>,
}

impl Sse {
    pub fn open(response: Response) -> Sse {
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["content-type"], "text/event-stream");
        let events = Arc::new(Mutex::new(Vec::new()));
        let ended = Arc::new(Mutex::new(false));
        let (e, d) = (events.clone(), ended.clone());
        std::thread::spawn(move || {
            let mut reader = BufReader::new(response);
            let (mut event, mut data) = (String::new(), String::new());
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let l = line.trim_end_matches('\n');
                if l.is_empty() {
                    if !event.is_empty() && !data.is_empty() {
                        e.lock()
                            .unwrap()
                            .push(Event { event: event.clone(), data: serde_json::from_str(&data).unwrap() });
                    }
                    event.clear();
                    data.clear();
                } else if let Some(v) = l.strip_prefix("event: ") {
                    event = v.to_string();
                } else if let Some(v) = l.strip_prefix("data: ") {
                    data = v.to_string();
                }
            }
            *d.lock().unwrap() = true;
        });
        Sse { events, ended }
    }

    pub fn wait(&self, count: usize) -> Vec<Event> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let events = self.events.lock().unwrap().clone();
            if events.len() >= count {
                return events;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {count} SSE events, have {events:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn take(&self, count: usize) -> Vec<Event> {
        let events = self.wait(count);
        self.events.lock().unwrap().clear();
        events
    }

    pub fn wait_ended(&self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !*self.ended.lock().unwrap() {
            assert!(Instant::now() < deadline, "SSE stream did not end");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

pub fn utc_today_at(time: &str) -> String {
    format!("{}T{time}Z", chrono_like_today())
}

fn chrono_like_today() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let days = secs.div_euclid(86_400);
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{:02}-{:02}", if m <= 2 { y + 1 } else { y }, m, d)
}

pub fn iso_ago(ms: i64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64 - ms;
    let secs = now.div_euclid(1000);
    let millis = now.rem_euclid(1000);
    let day_secs = secs.rem_euclid(86_400);
    format!(
        "{}T{:02}:{:02}:{:02}.{:03}Z",
        chrono_like_today(),
        day_secs / 3600,
        day_secs % 3600 / 60,
        day_secs % 60,
        millis
    )
}
