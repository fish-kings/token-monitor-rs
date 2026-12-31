//! OpenCode's model list since version 2.6: a row of `kv` in its database, no
//! longer `models.json`.
//!
//! The key is `models-dev:v<format>:catalog`, the value `{ digest, base, … }`.
//! `base` is a gzipped array in base64, about 10 MB for 11 700 models:
//! `[{ info: { id }, models: [{ id, limit: { context, output } }] }]`. The row
//! `<key>:meta` repeats the digest, so that it can be compared without reading
//! the list.
//!
//! Whatever cannot be read counts as no list; `models.json` may still have one.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use base64::Engine;
use rusqlite::{Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::Value;

use crate::session_metadata::common::open_ro;

/// Several times what the list takes today, in the database and unpacked.
const MAX_ROW_BYTES: u64 = 16 * 1024 * 1024;
const MAX_LIST_BYTES: u64 = 128 * 1024 * 1024;
const MAX_CACHED: usize = 16;

/// Context windows by provider and model.
type Windows = HashMap<String, HashMap<String, u64>>;

#[derive(Clone)]
struct Cached {
    digest: String,
    written: (i64, i64),
    /// `None`: this row has no list that can be read.
    windows: Option<Arc<Windows>>,
}

#[derive(Deserialize)]
struct Row {
    #[serde(default)]
    digest: String,
    base: String,
}

#[derive(Deserialize)]
struct Provider {
    info: Info,
    models: Vec<Model>,
}

#[derive(Deserialize)]
struct Info {
    id: String,
}

#[derive(Deserialize)]
struct Model {
    id: String,
    #[serde(default)]
    limit: Value,
}

/// The model's window by the first of `databases` whose list has it.
pub(super) fn window(databases: &[PathBuf], provider: &str, model: &str) -> Option<u64> {
    databases.iter().find_map(|database| windows(database)?.get(provider)?.get(model).copied())
}

/// The list of the newest format there is, if it can be read, else of the one
/// before.
fn windows(database: &Path) -> Option<Arc<Windows>> {
    let conn = open_ro(database)?;
    let mut stmt = conn.prepare("SELECT key FROM kv WHERE key GLOB 'models-dev:v[0-9]*:catalog'").ok()?;
    let mut keys: Vec<(u64, String)> = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .ok()?
        .flatten()
        .filter_map(|key| {
            let version = key.strip_prefix("models-dev:v")?.strip_suffix(":catalog")?.parse().ok()?;
            Some((version, key))
        })
        .collect();
    keys.sort_by(|a, b| b.cmp(a));
    keys.iter().find_map(|(_, key)| cached(database, &conn, key))
}

fn cached(database: &Path, conn: &Connection, key: &str) -> Option<Arc<Windows>> {
    static CACHE: LazyLock<Mutex<HashMap<(PathBuf, String), Cached>>> = LazyLock::new(Mutex::default);
    let place = (database.to_path_buf(), key.to_string());
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let known = cache.get(&place);
    let digest = digest(conn, key);
    if let Some(known) = known.filter(|known| !known.digest.is_empty() && Some(&known.digest) == digest.as_ref()) {
        return known.windows.clone();
    }
    // Without a digest to go by, or while only one of the two rows is new.
    let written = conn
        .query_row("SELECT time_updated, length(value) FROM kv WHERE key = ?", [key], |r| Ok((r.get(0)?, r.get(1)?)))
        .ok()?;
    if let Some(known) = known.filter(|known| known.written == written) {
        return known.windows.clone();
    }
    let value: Option<Vec<u8>> = conn
        .query_row(
            "SELECT CAST(value AS BLOB) FROM kv WHERE key = ? AND length(CAST(value AS BLOB)) <= ?",
            rusqlite::params![key, MAX_ROW_BYTES as i64],
            |row| row.get(0),
        )
        .optional()
        .ok()?;
    let row: Option<Row> = value.and_then(|value| serde_json::from_slice(&value).ok());
    let windows = row.as_ref().and_then(|row| unpack(&row.base, MAX_LIST_BYTES)).map(Arc::new);
    if cache.len() >= MAX_CACHED {
        cache.clear();
    }
    let digest = row.map(|row| row.digest).unwrap_or_default();
    cache.insert(place, Cached { digest, written, windows: windows.clone() });
    windows
}

/// The digest beside the list.
fn digest(conn: &Connection, key: &str) -> Option<String> {
    let meta: String = conn
        .query_row("SELECT value FROM kv WHERE key = ? AND length(value) < 65536", [format!("{key}:meta")], |r| {
            r.get(0)
        })
        .ok()?;
    let meta: Value = serde_json::from_str(&meta).ok()?;
    meta.get("digest").and_then(Value::as_str).filter(|digest| !digest.is_empty()).map(str::to_string)
}

/// `None` for anything but a list with a window in it, of at most `limit`
/// bytes.
fn unpack(base: &str, limit: u64) -> Option<Windows> {
    let packed = base64::engine::general_purpose::STANDARD.decode(base).ok()?;
    let mut list = Vec::new();
    flate2::read::GzDecoder::new(&packed[..]).take(limit + 1).read_to_end(&mut list).ok()?;
    if list.len() as u64 > limit {
        return None;
    }
    let providers: Vec<Provider> = serde_json::from_slice(&list).ok()?;
    let mut windows = Windows::new();
    for provider in providers {
        let models = provider.models.into_iter().filter_map(|model| {
            let window = model.limit.get("context").and_then(Value::as_u64).filter(|window| *window > 0)?;
            Some((model.id, window))
        });
        windows.entry(provider.info.id).or_default().extend(models);
    }
    Some(windows).filter(|windows| windows.values().any(|models| !models.is_empty()))
}

#[cfg(test)]
pub(super) mod tests {
    use std::io::Write;

    use serde_json::json;

    use super::super::super::tests::Home;
    use super::*;

    fn pack(list: &[u8]) -> String {
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gzip.write_all(list).unwrap();
        base64::engine::general_purpose::STANDARD.encode(gzip.finish().unwrap())
    }

    /// A list where provider `p` has `models`.
    pub(in super::super) fn list(models: &[(&str, u64)]) -> String {
        let models: Vec<Value> = models
            .iter()
            .map(|(id, window)| json!({"id":id,"modelID":"other","limit":{"context":window,"output":1}}))
            .collect();
        pack(json!([{"info":{"id":"p","name":"P"},"models":models,"environment":[]}]).to_string().as_bytes())
    }

    pub(in super::super) fn put(conn: &Connection, version: &str, digest: Option<&str>, base: &str, time: i64) {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY, value TEXT NOT NULL,
             time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL)",
        )
        .unwrap();
        let key = format!("models-dev:{version}:catalog");
        let set = |key: &str, value: String| {
            conn.execute("INSERT OR REPLACE INTO kv VALUES (?, ?, 0, ?)", rusqlite::params![key, value, time]).unwrap();
        };
        set(&key, json!({"version":"2.6.6","digest":digest.unwrap_or_default(),"base":base}).to_string());
        if let Some(digest) = digest {
            set(&format!("{key}:meta"), json!({"digest":digest,"updatedAt":time}).to_string());
        }
    }

    fn database(name: &str) -> (Home, [PathBuf; 1], Connection) {
        let home = Home::new(&format!("catalog-{name}"));
        let path = home.0.join("opencode.db");
        let conn = Connection::open(&path).unwrap();
        (home, [path], conn)
    }

    #[test]
    fn the_newest_format_that_can_be_read_counts() {
        let (_home, db, conn) = database("formats");
        assert_eq!(window(&db, "p", "m"), None, "no table");
        put(&conn, "v9", Some("a"), &list(&[("m", 9), ("old", 9), ("none", 0)]), 1);
        assert_eq!(window(&db, "p", "m"), Some(9));
        assert_eq!([window(&db, "p", "none"), window(&db, "p", "x"), window(&db, "x", "m")], [None; 3]);
        put(&conn, "v10", Some("b"), &list(&[("m", 10)]), 1);
        assert_eq!((window(&db, "p", "m"), window(&db, "p", "old")), (Some(10), None));
        put(&conn, "v11", Some("c"), "not base64!", 1);
        put(&conn, "v12", Some("d"), &base64::engine::general_purpose::STANDARD.encode("not gzip"), 1);
        put(&conn, "v13", Some("e"), &pack(b"{\"providers\":[]}"), 1);
        put(&conn, "v14", Some("f"), &pack(b"[{\"info\""), 1);
        put(&conn, "v15", Some("g"), &pack(b"[]"), 1);
        put(&conn, "vnext", Some("h"), &list(&[("m", 1)]), 1);
        conn.execute("INSERT INTO kv VALUES ('models-dev:v16:catalog', 'not json', 0, 0)", []).unwrap();
        for _ in 0..2 {
            assert_eq!(window(&db, "p", "m"), Some(10));
        }
    }

    #[test]
    fn a_new_list_is_read_and_a_known_one_is_not() {
        let (_home, db, conn) = database("changes");
        put(&conn, "v9", Some("a"), &list(&[("m", 1)]), 1);
        assert_eq!(window(&db, "p", "m"), Some(1));
        put(&conn, "v9", Some("a"), "gone", 2);
        assert_eq!(window(&db, "p", "m"), Some(1), "the digest is the same");
        put(&conn, "v9", Some("b"), &list(&[("m", 2)]), 3);
        assert_eq!(window(&db, "p", "m"), Some(2));
        conn.execute("DELETE FROM kv", []).unwrap();
        assert_eq!(window(&db, "p", "m"), None);
        put(&conn, "v9", None, &list(&[("m", 3)]), 4);
        assert_eq!(window(&db, "p", "m"), Some(3));
        put(&conn, "v9", None, &list(&[("m", 4)]), 5);
        assert_eq!(window(&db, "p", "m"), Some(4));
    }

    #[test]
    fn a_list_beyond_the_limit_is_not_unpacked() {
        let packed = pack(&[b"[", &vec![b' '; 5000][..], b"]"].concat());
        assert!(packed.len() < 200);
        assert_eq!(unpack(&packed, 5000), None);
        let list = list(&[("m", 7)]);
        assert_eq!(unpack(&list, 10), None);
        assert_eq!(unpack(&list, 5000).unwrap()["p"]["m"], 7);
    }

    #[test]
    fn a_locked_database_has_no_list() {
        let (_home, db, conn) = database("locked");
        put(&conn, "v9", Some("a"), &list(&[("m", 1)]), 1);
        conn.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let start = std::time::Instant::now();
        assert_eq!(window(&db, "p", "m"), None);
        assert!(start.elapsed().as_secs() < 5);
        conn.execute_batch("COMMIT").unwrap();
        assert_eq!(window(&db, "p", "m"), Some(1));
    }
}
