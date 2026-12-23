//! One collector per user (upstream `src/shared/usage/collectorLock.js`):
//! an empty SQLite database whose open transaction is the lock. The Agent
//! takes `BEGIN IMMEDIATE`; a desktop app taking `BEGIN EXCLUSIVE` on the
//! same file is told apart by whether a read still succeeds. The OS
//! releases the lock when the process exits, crashes included.
//!
//! The rewrite locks its own `rs-collector-lock.sqlite`, never upstream's.

use std::path::PathBuf;
use std::sync::Mutex;

use crate::config::{Env, shared_data_dir};

const FILE_NAME: &str = "rs-collector-lock.sqlite";

static HELD: Mutex<Vec<rusqlite::Connection>> = Mutex::new(Vec::new());

fn conflict(owner: &str) -> anyhow::Error {
    anyhow::anyhow!(match owner {
        "widget" => "Token Monitor Widget is already collecting. Quit the Widget before starting the Agent.",
        "agent" => "Token Monitor Agent is already collecting. Stop it before starting another Agent.",
        _ => "Token Monitor is already collecting. Quit the Widget or stop the running Agent.",
    })
}

fn busy(error: &rusqlite::Error) -> bool {
    matches!(error, rusqlite::Error::SqliteFailure(e, _) if e.code == rusqlite::ErrorCode::DatabaseBusy)
}

/// `collectorOwner(db)`: readers pass an IMMEDIATE lock, not an EXCLUSIVE one.
fn owner(db: &rusqlite::Connection) -> &'static str {
    match db.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get::<_, i64>(0)) {
        Ok(_) => "agent",
        Err(e) if busy(&e) => "widget",
        Err(_) => "unknown",
    }
}

/// `claimCollector('agent')`: in the default data directory and the
/// configured one (when `TOKEN_MONITOR_SHARED_DIR` points elsewhere).
pub fn claim_collector(env: &Env) -> anyhow::Result<()> {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    if !held.is_empty() {
        return Ok(());
    }
    let mut default_env = env.clone();
    default_env.remove("TOKEN_MONITOR_SHARED_DIR");
    let mut roots: Vec<PathBuf> = Vec::new();
    for dir in [shared_data_dir(&default_env), shared_data_dir(env)] {
        crate::settings::create_private_dir(&dir)?;
        let root = std::fs::canonicalize(&dir)?;
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    let mut opened = Vec::new();
    for root in roots {
        let db = rusqlite::Connection::open(root.join(FILE_NAME))?;
        db.busy_timeout(std::time::Duration::ZERO)?;
        if let Err(error) = db.execute_batch("BEGIN IMMEDIATE") {
            if busy(&error) {
                return Err(conflict(owner(&db)));
            }
            return Err(error.into());
        }
        opened.push(db);
    }
    held.extend(opened);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_claim_in_another_process_is_refused() {
        let dir = std::env::temp_dir().join(format!("tm-cli-lock-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE_NAME);
        let first = rusqlite::Connection::open(&path).unwrap();
        first.execute_batch("BEGIN IMMEDIATE").unwrap();
        let second = rusqlite::Connection::open(&path).unwrap();
        second.busy_timeout(std::time::Duration::ZERO).unwrap();
        let err = second.execute_batch("BEGIN IMMEDIATE").unwrap_err();
        assert!(busy(&err));
        assert_eq!(owner(&second), "agent");
        drop(first);
        let _ = std::fs::remove_dir_all(dir);
    }
}
