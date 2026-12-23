//! `electron/discordIpcClient.js`: Discord's local RPC over its IPC socket
//! (`discord-ipc-N` in the temp dir; named pipes on Windows). Frames are
//! `op u32 LE` + `len u32 LE` + JSON. Only the local socket is used.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

/// `IPC_OPCODE`
pub const OP_HANDSHAKE: u32 = 0;
pub const OP_FRAME: u32 = 1;
pub const OP_CLOSE: u32 = 2;
pub const OP_PING: u32 = 3;
pub const OP_PONG: u32 = 4;

pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
pub const STALE_TIMEOUT: Duration = Duration::from_secs(60);
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

#[cfg(target_os = "linux")]
const FLATPAK_APPS: [&str; 4] =
    ["com.discordapp.Discord", "com.discordapp.DiscordCanary", "com.discordapp.DiscordPTB", "dev.vencord.Vesktop"];

/// `encodeFrame(op, payload)`
pub fn encode_frame(op: u32, payload: Option<&Value>) -> Vec<u8> {
    let body = payload.map(|p| serde_json::to_vec(p).unwrap_or_default()).unwrap_or_default();
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(&op.to_le_bytes());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

/// Incremental frame reader (`handleChunk`).
#[derive(Default)]
pub struct Decoder {
    buffer: Vec<u8>,
}

impl Decoder {
    /// Feed bytes; returns the complete frames, or `Err` on an oversized
    /// frame. Unparsable JSON bodies are skipped.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<(u32, Value)>, &'static str> {
        self.buffer.extend_from_slice(chunk);
        let mut frames = Vec::new();
        while self.buffer.len() >= 8 {
            let op = u32::from_le_bytes(self.buffer[0..4].try_into().unwrap_or_default());
            let len = u32::from_le_bytes(self.buffer[4..8].try_into().unwrap_or_default()) as usize;
            if len > MAX_FRAME_BYTES {
                return Err("Discord IPC frame exceeded maximum size");
            }
            if self.buffer.len() < 8 + len {
                break;
            }
            let packet: Vec<u8> = self.buffer.drain(..8 + len).skip(8).collect();
            if let Ok(value) = serde_json::from_slice::<Value>(&packet) {
                frames.push((op, value));
            }
        }
        Ok(frames)
    }
}

/// `resolveTempDir()`
fn temp_dir() -> PathBuf {
    let raw = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
        .unwrap_or_else(|| "/tmp".into());
    std::fs::canonicalize(&raw).unwrap_or_else(|_| PathBuf::from(raw))
}

/// `resolveCandidatePaths()`
pub fn candidate_paths() -> Vec<PathBuf> {
    if cfg!(windows) {
        return (0..10).map(|id| PathBuf::from(format!(r"\\?\pipe\discord-ipc-{id}"))).collect();
    }
    let tmp = temp_dir();
    #[cfg(target_os = "linux")]
    let dirs: Vec<PathBuf> = [tmp.clone(), tmp.join("snap.discord")]
        .into_iter()
        .chain(FLATPAK_APPS.iter().map(|app| tmp.join("app").join(app)))
        .collect();
    #[cfg(not(target_os = "linux"))]
    let dirs = [tmp];
    dirs.iter()
        .flat_map(|dir| (0..10).map(move |id| dir.join(format!("discord-ipc-{id}"))))
        .filter(|p| p.exists())
        .collect()
}

/// A connected IPC stream: the writer, the reader thread's chunks, and how
/// to unblock that reader on close.
pub struct Conn {
    writer: Box<dyn Write + Send>,
    chunks: std::sync::mpsc::Receiver<Result<Vec<u8>, String>>,
    shutdown: Box<dyn FnMut() + Send>,
}

impl Drop for Conn {
    fn drop(&mut self) {
        (self.shutdown)();
    }
}

fn spawn_reader(mut reader: impl Read + Send + 'static) -> std::sync::mpsc::Receiver<Result<Vec<u8>, String>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("discord-ipc-read".into())
        .spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                // Keep reading while the worker listens; stop on close/error.
                let (message, more) = match reader.read(&mut buf) {
                    Ok(0) => (Err("Discord IPC connection closed before ready".to_string()), false),
                    Ok(n) => (Ok(buf[..n].to_vec()), true),
                    Err(e) => (Err(e.to_string()), false),
                };
                if tx.send(message).is_err() || !more {
                    break;
                }
            }
        })
        .ok();
    rx
}

/// `dialSocket(path)`
fn dial(path: &PathBuf) -> std::io::Result<Conn> {
    #[cfg(unix)]
    {
        let stream = std::os::unix::net::UnixStream::connect(path)?;
        let reader = stream.try_clone()?;
        let closer = stream.try_clone()?;
        Ok(Conn {
            writer: Box::new(stream),
            chunks: spawn_reader(reader),
            shutdown: Box::new(move || {
                let _ = closer.shutdown(std::net::Shutdown::Both);
            }),
        })
    }
    #[cfg(windows)]
    {
        // A named pipe opens like a file (compile-checked only here).
        let file = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
        let reader = file.try_clone()?;
        Ok(Conn { writer: Box::new(file), chunks: spawn_reader(reader), shutdown: Box::new(|| {}) })
    }
}

/// `formatActivity(activity)`
pub fn format_activity(activity: &Value, now_ms: i64) -> Value {
    let mut out = Map::new();
    out.insert("type".into(), activity.get("type").cloned().unwrap_or(json!(0)));
    out.insert("created_at".into(), json!(now_ms));
    out.insert("instance".into(), json!(activity.get("instance").and_then(Value::as_bool).unwrap_or(false)));
    for (from, to) in [("details", "details"), ("state", "state")] {
        if let Some(v) = activity.get(from).filter(|v| v.as_str().is_some_and(|s| !s.is_empty())) {
            out.insert(to.into(), v.clone());
        }
    }
    let start = activity.get("startTimestamp").and_then(Value::as_i64).filter(|v| *v != 0);
    let end = activity.get("endTimestamp").and_then(Value::as_i64).filter(|v| *v != 0);
    if start.is_some() || end.is_some() {
        let mut ts = Map::new();
        if let Some(s) = start {
            ts.insert("start".into(), json!(s));
        }
        if let Some(e) = end {
            ts.insert("end".into(), json!(e));
        }
        out.insert("timestamps".into(), Value::Object(ts));
    }
    let text = |k: &str| activity.get(k).and_then(Value::as_str).filter(|s| !s.is_empty());
    if text("largeImageKey").or(text("smallImageKey")).or(text("largeImageText")).or(text("smallImageText")).is_some() {
        let mut assets = Map::new();
        for (from, to) in [
            ("largeImageKey", "large_image"),
            ("largeImageText", "large_text"),
            ("smallImageKey", "small_image"),
            ("smallImageText", "small_text"),
        ] {
            if let Some(v) = text(from) {
                assets.insert(to.into(), json!(v));
            }
        }
        out.insert("assets".into(), Value::Object(assets));
    }
    if let Some(buttons) = activity.get("buttons").and_then(Value::as_array).filter(|b| !b.is_empty()) {
        out.insert("buttons".into(), Value::Array(buttons.clone()));
    }
    Value::Object(out)
}

fn nonce() -> String {
    let mut bytes = [0u8; 16];
    let _ = getrandom::fill(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let h: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// What one poll observed.
#[derive(Debug, PartialEq)]
pub enum Event {
    /// A request answered with `evt: ERROR` (its message).
    RequestFailed(String),
    /// The connection closed after READY (`disconnected`).
    Disconnected,
}

/// `DiscordIpcClient` (blocking; polled by the RPC worker).
pub struct Client {
    client_id: String,
    conn: Option<Conn>,
    decoder: Decoder,
    ready: bool,
    pending: Vec<(String, Instant)>,
    heartbeat_at: Instant,
    heartbeat_nonce: Option<String>,
    stale_at: Instant,
}

impl Client {
    pub fn new(client_id: &str) -> Self {
        let now = Instant::now();
        Self {
            client_id: client_id.into(),
            conn: None,
            decoder: Decoder::default(),
            ready: false,
            pending: Vec::new(),
            heartbeat_at: now,
            heartbeat_nonce: None,
            stale_at: now,
        }
    }

    fn send(&mut self, op: u32, payload: Option<&Value>) {
        if let Some(conn) = self.conn.as_mut() {
            // Close/error on read drives cleanup and reconnect.
            let _ = conn.writer.write_all(&encode_frame(op, payload));
        }
    }

    /// `login()`: dial the first answering socket, handshake, wait READY.
    pub fn login(&mut self) -> Result<(), String> {
        let candidates = candidate_paths();
        if candidates.is_empty() {
            return Err("Unable to find any Discord client".into());
        }
        let conn = candidates.iter().find_map(|p| dial(p).ok()).ok_or("Could not connect to Discord client")?;
        self.conn = Some(conn);
        self.send(OP_HANDSHAKE, Some(&json!({ "v": 1, "client_id": self.client_id })));
        let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
        while !self.ready {
            if Instant::now() >= deadline {
                self.close();
                return Err("Discord IPC handshake timed out".into());
            }
            if let Err(error) = self.read_once() {
                self.close();
                return Err(error);
            }
        }
        let now = Instant::now();
        self.heartbeat_at = now + HEARTBEAT_INTERVAL;
        self.stale_at = now + STALE_TIMEOUT;
        Ok(())
    }

    pub fn is_ready(&self) -> bool {
        self.ready && self.conn.is_some()
    }

    /// One read (≤200ms) and the frames it completes; `Err` when the
    /// connection is gone.
    fn read_once(&mut self) -> Result<Vec<Event>, String> {
        let Some(conn) = self.conn.as_mut() else { return Err("Discord IPC connection closed".into()) };
        let chunk = match conn.chunks.recv_timeout(Duration::from_millis(200)) {
            Ok(chunk) => chunk?,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Vec::new(),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err("Discord IPC connection closed".into()),
        };
        let frames = self.decoder.push(&chunk)?;
        let mut events = Vec::new();
        for (op, data) in frames {
            match op {
                OP_FRAME => {
                    if data.get("cmd").and_then(Value::as_str) == Some("DISPATCH")
                        && data.get("evt").and_then(Value::as_str) == Some("READY")
                    {
                        self.ready = true;
                        continue;
                    }
                    let Some(nonce) = data.get("nonce").and_then(Value::as_str) else { continue };
                    if let Some(i) = self.pending.iter().position(|(n, _)| n == nonce) {
                        self.pending.remove(i);
                        if data.get("evt").and_then(Value::as_str) == Some("ERROR") {
                            let message = data
                                .pointer("/data/message")
                                .and_then(Value::as_str)
                                .unwrap_or("Discord IPC request failed");
                            events.push(Event::RequestFailed(message.into()));
                        }
                    }
                }
                OP_CLOSE => {
                    let message = data
                        .get("message")
                        .and_then(Value::as_str)
                        .filter(|m| !m.is_empty())
                        .unwrap_or("Closed by Discord");
                    return Err(message.into());
                }
                OP_PING => self.send(OP_PONG, Some(&data)),
                OP_PONG if self.heartbeat_nonce.as_deref().is_some_and(|n| data.as_str() == Some(n)) => {
                    self.stale_at = Instant::now() + STALE_TIMEOUT;
                }
                _ => {}
            }
        }
        Ok(events)
    }

    /// Read, answer pings, run the heartbeat and expire requests.
    pub fn poll(&mut self) -> Vec<Event> {
        if self.conn.is_none() {
            return Vec::new();
        }
        let mut events = match self.read_once() {
            Ok(events) => events,
            Err(_) => return self.drop_connection(),
        };
        let now = Instant::now();
        if now >= self.stale_at {
            return self.drop_connection();
        }
        if now >= self.heartbeat_at {
            self.heartbeat_at = now + HEARTBEAT_INTERVAL;
            let n = nonce();
            self.send(OP_PING, Some(&json!(n)));
            self.heartbeat_nonce = Some(n);
        }
        self.pending.retain(|(_, at)| {
            let live = now < *at + REQUEST_TIMEOUT;
            if !live {
                events.push(Event::RequestFailed("Discord IPC SET_ACTIVITY timed out".into()));
            }
            live
        });
        events
    }

    fn drop_connection(&mut self) -> Vec<Event> {
        let was_ready = self.ready;
        self.close();
        if was_ready { vec![Event::Disconnected] } else { Vec::new() }
    }

    /// `request(cmd, args)`
    fn request(&mut self, cmd: &str, args: Value) -> Result<(), String> {
        if !self.is_ready() {
            return Err("Discord IPC client is not connected".into());
        }
        let n = nonce();
        self.pending.push((n.clone(), Instant::now()));
        self.send(OP_FRAME, Some(&json!({ "cmd": cmd, "args": args, "nonce": n })));
        Ok(())
    }

    /// `setActivity(activity, pid)`
    pub fn set_activity(&mut self, activity: &Value, now_ms: i64) -> Result<(), String> {
        let args = json!({ "pid": std::process::id(), "activity": format_activity(activity, now_ms) });
        self.request("SET_ACTIVITY", args)
    }

    /// `clearActivity(pid)`
    pub fn clear_activity(&mut self) -> Result<(), String> {
        self.request("SET_ACTIVITY", json!({ "pid": std::process::id() }))
    }

    /// `closeSocket()` / `destroy()`
    pub fn close(&mut self) {
        self.ready = false;
        self.conn = None;
        self.decoder = Decoder::default();
        self.pending.clear();
        self.heartbeat_nonce = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn frames_round_trip_and_split() {
        let frame = encode_frame(OP_FRAME, Some(&json!({ "cmd": "DISPATCH", "evt": "READY" })));
        assert_eq!(&frame[0..4], &1u32.to_le_bytes());
        let mut d = Decoder::default();
        assert!(d.push(&frame[..5]).unwrap().is_empty(), "a partial header waits");
        let frames = d.push(&frame[5..]).unwrap();
        assert_eq!(frames, vec![(OP_FRAME, json!({ "cmd": "DISPATCH", "evt": "READY" }))]);
        let mut big = Vec::new();
        big.extend_from_slice(&1u32.to_le_bytes());
        big.extend_from_slice(&((MAX_FRAME_BYTES + 1) as u32).to_le_bytes());
        assert!(Decoder::default().push(&big).is_err());
    }

    #[::core::prelude::v1::test]
    fn activity_matches_discord_shape() {
        let a = json!({
            "type": 0, "details": "Claude · 1.2M tokens", "state": "$3.10 today", "startTimestamp": 5,
            "largeImageKey": "logo", "largeImageText": "Token Monitor", "smallImageKey": "claude",
            "buttons": [{ "label": "View on GitHub", "url": "https://github.com/Javis603/token-monitor" }],
        });
        let f = format_activity(&a, 9);
        assert_eq!(f["created_at"], 9);
        assert_eq!(f["instance"], false);
        assert_eq!(f["timestamps"], json!({ "start": 5 }));
        assert_eq!(
            f["assets"],
            json!({ "large_image": "logo", "large_text": "Token Monitor", "small_image": "claude" })
        );
        assert_eq!(f["buttons"][0]["label"], "View on GitHub");
        assert!(format_activity(&json!({}), 0).get("assets").is_none());
    }

    #[cfg(unix)]
    #[::core::prelude::v1::test]
    fn client_handshakes_and_sets_activity_over_a_socket() {
        use std::os::unix::net::UnixListener;
        let dir = std::env::temp_dir().join(format!("tm-discord-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("discord-ipc-0");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut d = Decoder::default();
            let mut buf = [0u8; 4096];
            let mut seen = Vec::new();
            while seen.len() < 2 {
                let n = s.read(&mut buf).unwrap();
                for (op, v) in d.push(&buf[..n]).unwrap() {
                    if op == OP_HANDSHAKE {
                        s.write_all(&encode_frame(OP_FRAME, Some(&json!({ "cmd": "DISPATCH", "evt": "READY" }))))
                            .unwrap();
                    }
                    seen.push((op, v));
                }
            }
            let nonce = seen[1].1["nonce"].as_str().unwrap().to_string();
            s.write_all(&encode_frame(
                OP_FRAME,
                Some(&json!({ "nonce": nonce, "evt": "ERROR", "data": { "message": "nope" } })),
            ))
            .unwrap();
            seen
        });
        let mut c = Client::new("123");
        c.conn = Some(dial(&path).unwrap());
        c.send(OP_HANDSHAKE, Some(&json!({ "v": 1, "client_id": "123" })));
        while !c.ready {
            c.read_once().unwrap();
        }
        c.stale_at = Instant::now() + STALE_TIMEOUT;
        c.heartbeat_at = Instant::now() + HEARTBEAT_INTERVAL;
        c.set_activity(&json!({ "details": "x" }), 1).unwrap();
        let mut events = Vec::new();
        for _ in 0..20 {
            events.extend(c.poll());
            if !events.is_empty() {
                break;
            }
        }
        assert_eq!(events, vec![Event::RequestFailed("nope".into())]);
        let seen = server.join().unwrap();
        assert_eq!(seen[0].1["client_id"], "123");
        assert_eq!(seen[1].1["cmd"], "SET_ACTIVITY");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
