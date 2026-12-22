//! SQLite persistence — port of upstream `src/hub/sqliteStore.js`.
//!
//! One row per record part (`hub_records(name, part, value)`): each device's
//! sessions, projects and History rows are separate parts so a change to one
//! session rewrites only that row. `hub_metadata.revision` guards against a
//! second writer. WAL with `synchronous=FULL`, `user_version = 1`.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use indexmap::IndexMap;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};

pub const SECTIONS: [&str; 5] = ["devices", "fixedRanges", "projectPages", "syncSettings", "syncTitlePolicies"];

/// A stored document.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DocName {
    Root,
    Subscriptions,
    Section(&'static str, String),
}

impl DocName {
    fn key(&self) -> String {
        match self {
            DocName::Root => "[]".into(),
            DocName::Subscriptions => r#"["subscriptions"]"#.into(),
            DocName::Section(section, id) => json!([section, id]).to_string(),
        }
    }
}

/// Everything a Hub keeps on disk.
#[derive(Debug, Default, Clone)]
pub struct Loaded {
    pub root: Map<String, Value>,
    pub subscriptions: Option<Value>,
    pub sections: HashMap<&'static str, IndexMap<String, Value>>,
}

type Parts = IndexMap<String, String>;

fn put(parts: &mut Parts, key: Value, value: &Value) {
    parts.insert(key.to_string(), value.to_string());
}

/// `encode`: split a record into its parts.
fn encode(name: &DocName, record: &Value) -> Parts {
    let mut parts = Parts::new();
    let mut head = record.as_object().cloned().unwrap_or_default();
    let section = match name {
        DocName::Section(s, _) => *s,
        _ => "",
    };
    if section == "devices" {
        if let Some(periods) = record.get("periods").and_then(Value::as_object) {
            let mut head_periods = Map::new();
            for (period, source) in periods {
                let mut totals = source.as_object().cloned().unwrap_or_default();
                for kind in ["sessions", "projects"] {
                    let Some(rows) = source.get(kind).and_then(Value::as_object) else { continue };
                    for (key, value) in rows {
                        put(&mut parts, json!(["periods", period, kind, key]), value);
                    }
                    totals.insert(kind.into(), json!({}));
                }
                put(&mut parts, json!(["periods", period]), &Value::Object(totals));
                head_periods.insert(period.clone(), json!({}));
            }
            head.insert("periods".into(), Value::Object(head_periods));
        }
        if let Some(history) = record.get("history").and_then(Value::as_object) {
            let mut head_history = history.clone();
            for kind in ["daily", "dailyTotals", "monthly"] {
                let Some(rows) = history.get(kind).and_then(Value::as_array) else { continue };
                head_history.insert(kind.into(), json!([]));
                for (index, row) in rows.iter().enumerate() {
                    put(&mut parts, json!(["history", kind, index]), row);
                }
            }
            head.insert("history".into(), Value::Object(head_history));
        }
    } else if section == "fixedRanges" || section == "projectPages" {
        if let Some(ranges) = record.get("ranges").and_then(Value::as_object) {
            for (key, range) in ranges {
                put(&mut parts, json!(["ranges", key]), range);
            }
            head.insert("ranges".into(), json!({}));
        }
        if let Some(pages) = record.get("pages").and_then(Value::as_array) {
            head.insert("pages".into(), Value::Array(pages.iter().map(|_| json!([])).collect()));
            for (index, page) in pages.iter().enumerate() {
                let mut keys = Vec::new();
                for row in page.as_array().into_iter().flatten() {
                    let Some(row) = row.as_array().filter(|r| !r.is_empty()) else { continue };
                    let identity = &row[..row.len() - 1];
                    keys.push(Value::Array(identity.to_vec()));
                    let mut detail = vec![json!("detail")];
                    detail.extend(identity.iter().cloned());
                    put(&mut parts, Value::Array(detail), &row[row.len() - 1]);
                }
                put(&mut parts, json!(["pages", index]), &Value::Array(keys));
            }
        }
    }
    put(&mut parts, json!([]), &Value::Object(head));
    parts
}

/// `decode`: reassemble a record from its parts.
fn decode(parts: &Parts) -> Result<Value> {
    let mut record: Value = serde_json::from_str(parts.get("[]").ok_or_else(|| anyhow!("Invalid Hub record"))?)?;
    let mut details = Vec::new();
    for (key, value) in parts {
        let fields: Vec<Value> = serde_json::from_str(key)?;
        if fields.is_empty() || fields[0] == "detail" {
            continue;
        }
        let first = fields[0].as_str().unwrap_or("");
        let field = |i: usize| fields.get(i).and_then(Value::as_str).unwrap_or("").to_string();
        let parsed: Value = serde_json::from_str(value)?;
        match first {
            "periods" if fields.len() == 4 => details.push((field(1), field(2), field(3), parsed)),
            "pages" => {
                let index =
                    fields.get(1).and_then(Value::as_u64).ok_or_else(|| anyhow!("Invalid Hub record"))? as usize;
                let rows: Vec<Value> = parsed
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|identity| {
                        let mut key = vec![json!("detail")];
                        key.extend(identity.as_array().cloned().unwrap_or_default());
                        let detail = parts
                            .get(&Value::Array(key).to_string())
                            .and_then(|v| serde_json::from_str::<Value>(v).ok())
                            .unwrap_or(Value::Null);
                        let mut row = identity.as_array().cloned().unwrap_or_default();
                        row.push(detail);
                        Value::Array(row)
                    })
                    .collect();
                let pages = record
                    .get_mut("pages")
                    .and_then(Value::as_array_mut)
                    .ok_or_else(|| anyhow!("Invalid Hub record"))?;
                if index < pages.len() {
                    pages[index] = Value::Array(rows);
                }
            }
            "history" if ["daily", "monthly", "dailyTotals"].contains(&field(1).as_str()) => {
                let index = fields.get(2).and_then(Value::as_u64).unwrap_or(0) as usize;
                let rows = record
                    .pointer_mut(&format!("/history/{}", field(1)))
                    .and_then(Value::as_array_mut)
                    .ok_or_else(|| anyhow!("Invalid Hub record"))?;
                if rows.len() <= index {
                    rows.resize(index + 1, Value::Null);
                }
                rows[index] = parsed;
            }
            "ranges" | "periods" => {
                let target = record
                    .get_mut(first)
                    .and_then(Value::as_object_mut)
                    .ok_or_else(|| anyhow!("Invalid Hub record"))?;
                target.insert(field(1), parsed);
            }
            _ => bail!("Invalid Hub record"),
        }
    }
    for (period, kind, key, value) in details {
        if !["sessions", "projects"].contains(&kind.as_str()) {
            bail!("Invalid period detail");
        }
        let rows = record.pointer_mut(&format!("/periods/{}/{kind}", escape(&period))).and_then(Value::as_object_mut);
        rows.ok_or_else(|| anyhow!("Invalid period detail"))?.insert(key, value);
    }
    Ok(record)
}

fn escape(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

pub struct Store {
    conn: Connection,
    revision: i64,
    rows: HashMap<String, Parts>,
}

impl Store {
    /// Opens (or creates) the database and returns its contents.
    pub fn open(path: &Path) -> Result<(Store, Loaded)> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        conn.busy_timeout(std::time::Duration::from_millis(2000))?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version != 0 && version != 1 {
            bail!("Unsupported Hub database version");
        }
        if version == 0 && conn.query_row("SELECT 1 FROM sqlite_schema LIMIT 1", [], |_| Ok(())).optional()?.is_some() {
            bail!("Unknown database format");
        }
        let mode: String = conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
        if mode != "wal" {
            bail!("Hub requires WAL support");
        }
        conn.execute_batch("PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON")?;
        let mut store = Store { conn, revision: 0, rows: HashMap::new() };
        if version == 0 {
            store.conn.execute_batch(
                "BEGIN IMMEDIATE;
                 CREATE TABLE hub_records(name TEXT NOT NULL, part TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY(name, part));
                 CREATE TABLE hub_metadata(revision INTEGER NOT NULL, digest TEXT);
                 INSERT INTO hub_metadata VALUES (0, NULL);
                 PRAGMA user_version=1;
                 COMMIT;",
            )?;
            let mut loaded = Loaded::default();
            loaded.root.insert("version".into(), json!(1));
            return Ok((store, loaded));
        }
        store.revision = store.conn.query_row("SELECT revision FROM hub_metadata", [], |r| r.get(0))?;
        let mut grouped: IndexMap<String, Parts> = IndexMap::new();
        {
            let mut statement = store.conn.prepare("SELECT name, part, value FROM hub_records ORDER BY rowid")?;
            let mut query = statement.query([])?;
            while let Some(row) = query.next()? {
                let (name, part, value): (String, String, String) = (row.get(0)?, row.get(1)?, row.get(2)?);
                grouped.entry(name).or_default().insert(part, value);
            }
        }
        let mut loaded = Loaded::default();
        for (name, parts) in &grouped {
            let record = decode(parts)?;
            match name.as_str() {
                "[]" => {
                    loaded.root =
                        record.as_object().cloned().ok_or_else(|| anyhow!("Invalid or unsupported Hub snapshot"))?
                }
                r#"["subscriptions"]"# => loaded.subscriptions = Some(record),
                _ => {
                    let key: Vec<String> = serde_json::from_str(name)?;
                    let section = SECTIONS
                        .iter()
                        .find(|s| key.first().map(String::as_str) == Some(**s))
                        .ok_or_else(|| anyhow!("Unknown Hub record type"))?;
                    if !record.is_object() {
                        bail!("Invalid Hub snapshot section: {section}");
                    }
                    loaded.sections.entry(section).or_default().insert(key.get(1).cloned().unwrap_or_default(), record);
                }
            }
        }
        if loaded.root.get("version").is_some_and(|v| *v != json!(1)) {
            bail!("Invalid or unsupported Hub snapshot");
        }
        store.rows = grouped.into_iter().collect();
        Ok((store, loaded))
    }

    /// Commits the changed documents (`None` deletes one) in one
    /// transaction. On failure nothing is written and the cache is kept.
    pub fn write(&mut self, docs: &[(DocName, Option<Value>)]) -> Result<()> {
        let encoded: Vec<(String, Option<Parts>)> =
            docs.iter().map(|(name, value)| (name.key(), value.as_ref().map(|v| encode(name, v)))).collect();
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, rusqlite::TransactionBehavior::Immediate)?;
        let changed =
            tx.execute("UPDATE hub_metadata SET revision=revision+1 WHERE revision=?", params![self.revision])?;
        if changed == 0 {
            bail!("Hub database modified by another connection");
        }
        for (name, parts) in &encoded {
            let old = self.rows.get(name);
            match parts {
                None => {
                    tx.execute("DELETE FROM hub_records WHERE name=?", params![name])?;
                }
                Some(parts) => {
                    for key in old.into_iter().flat_map(|o| o.keys()) {
                        if !parts.contains_key(key) {
                            tx.execute("DELETE FROM hub_records WHERE name=? AND part=?", params![name, key])?;
                        }
                    }
                    for (key, value) in parts {
                        if old.and_then(|o| o.get(key)) != Some(value) {
                            tx.execute(
                                "INSERT INTO hub_records VALUES (?, ?, ?) ON CONFLICT(name, part) DO UPDATE SET value=excluded.value",
                                params![name, key, value],
                            )?;
                        }
                    }
                }
            }
        }
        tx.commit()?;
        self.revision += 1;
        for (name, parts) in encoded {
            match parts {
                Some(parts) => self.rows.insert(name, parts),
                None => self.rows.remove(&name),
            };
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_round_trip_through_parts() {
        let dir = std::env::temp_dir().join(format!("tm-hub-store-{}", uuid::Uuid::new_v4()));
        let path = dir.join("rs-hub.sqlite");
        let device = json!({"deviceId": "a/b", "periods": {"today": {"totalTokens": 1, "sessions": {"x": {"t": 1}}, "projects": {"p": {"tokens": 1}}}},
            "history": {"daily": [{"date": "2026-01-01"}], "monthly": [], "summary": {}}});
        let page = json!({"revision": "r", "pageCount": 1, "pages": [[["k", {"tokens": 1}]]]});
        {
            let (mut store, loaded) = Store::open(&path).unwrap();
            assert_eq!(loaded.root["version"], 1);
            store
                .write(&[
                    (DocName::Root, Some(json!({"version": 1, "devices": {}}))),
                    (DocName::Section("devices", "a/b".into()), Some(device.clone())),
                    (DocName::Section("projectPages", "a/b".into()), Some(page.clone())),
                    (DocName::Subscriptions, Some(json!({"version": 2, "updatedAt": "", "subscriptions": []}))),
                ])
                .unwrap();
            let mut changed = device.clone();
            changed["periods"]["today"]["sessions"]["y"] = json!({"t": 2});
            store.write(&[(DocName::Section("devices", "a/b".into()), Some(changed))]).unwrap();
        }
        let (_, loaded) = Store::open(&path).unwrap();
        let stored = &loaded.sections["devices"]["a/b"];
        assert_eq!(stored["periods"]["today"]["sessions"]["y"]["t"], 2);
        assert_eq!(stored["history"]["daily"][0]["date"], "2026-01-01");
        assert_eq!(loaded.sections["projectPages"]["a/b"], page);
        assert_eq!(loaded.subscriptions.unwrap()["version"], 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_second_writer_is_detected() {
        let dir = std::env::temp_dir().join(format!("tm-hub-store-{}", uuid::Uuid::new_v4()));
        let path = dir.join("rs-hub.sqlite");
        let (mut first, _) = Store::open(&path).unwrap();
        let (mut second, _) = Store::open(&path).unwrap();
        first.write(&[(DocName::Root, Some(json!({"version": 1})))]).unwrap();
        assert!(second.write(&[(DocName::Root, Some(json!({"version": 1})))]).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
