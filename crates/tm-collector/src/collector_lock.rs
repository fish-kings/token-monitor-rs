//! One collector per user (upstream `src/shared/usage/collectorLock.js`):
//! an empty SQLite database whose open transaction is the lock. The Agent
//! takes `BEGIN IMMEDIATE`, the desktop app `BEGIN EXCLUSIVE`; a reader can
//! still pass the former, which tells the two owners apart for the message.
//! The OS releases the lock when the process exits, crashes included.
//!
//! The rewrite locks its own `rs-collector-lock.sqlite`, never upstream's.

use std::path::PathBuf;
use std::sync::Mutex;

pub const FILE_NAME: &str = "rs-collector-lock.sqlite";

static HELD: Mutex<Vec<rusqlite::Connection>> = Mutex::new(Vec::new());

/// Who claims the lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Agent,
    Widget,
}

/// `COLLECTOR_BUSY` with its `owner`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    Agent,
    Widget,
    Unknown,
}

#[derive(Debug)]
pub enum ClaimError {
    Busy(Owner),
    Other(anyhow::Error),
}

impl std::fmt::Display for ClaimError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClaimError::Busy(Owner::Widget) => {
                f.write_str("Token Monitor Widget is already collecting. Quit the Widget before starting the Agent.")
            }
            ClaimError::Busy(Owner::Agent) => {
                f.write_str("Token Monitor Agent is already collecting. Stop it before starting another Agent.")
            }
            ClaimError::Busy(Owner::Unknown) => {
                f.write_str("Token Monitor is already collecting. Quit the Widget or stop the running Agent.")
            }
            ClaimError::Other(e) => write!(f, "{e:#}"),
        }
    }
}

impl std::error::Error for ClaimError {}

fn busy(error: &rusqlite::Error) -> bool {
    matches!(error, rusqlite::Error::SqliteFailure(e, _) if e.code == rusqlite::ErrorCode::DatabaseBusy)
}

/// `collectorOwner(db)`.
fn owner(db: &rusqlite::Connection) -> Owner {
    match db.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get::<_, i64>(0)) {
        Ok(_) => Owner::Agent,
        Err(e) if busy(&e) => Owner::Widget,
        Err(_) => Owner::Unknown,
    }
}

fn other(e: impl Into<anyhow::Error>) -> ClaimError {
    ClaimError::Other(e.into())
}

/// `claimCollector(role)` in every distinct data directory of `dirs` (the
/// default one and a configured override). Held until the process exits.
pub fn claim(role: Role, dirs: &[PathBuf]) -> Result<(), ClaimError> {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    if !held.is_empty() {
        return Ok(());
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(dir).map_err(other)?;
        let root = std::fs::canonicalize(dir).map_err(other)?;
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    let mut opened = Vec::new();
    for root in roots {
        let db = rusqlite::Connection::open(root.join(FILE_NAME)).map_err(other)?;
        db.busy_timeout(std::time::Duration::ZERO).map_err(other)?;
        let begin = if role == Role::Widget { "BEGIN EXCLUSIVE" } else { "BEGIN IMMEDIATE" };
        if let Err(error) = db.execute_batch(begin) {
            if busy(&error) {
                return Err(ClaimError::Busy(owner(&db)));
            }
            return Err(other(error));
        }
        opened.push(db);
    }
    held.extend(opened);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(path: &std::path::Path) -> rusqlite::Connection {
        let db = rusqlite::Connection::open(path).unwrap();
        db.busy_timeout(std::time::Duration::ZERO).unwrap();
        db
    }

    #[test]
    fn agent_and_widget_exclude_each_other() {
        let dir = std::env::temp_dir().join(format!("tm-collector-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE_NAME);
        // An Agent holds IMMEDIATE: the widget's EXCLUSIVE fails, a read passes.
        let agent = open(&path);
        agent.execute_batch("BEGIN IMMEDIATE").unwrap();
        let widget = open(&path);
        assert!(busy(&widget.execute_batch("BEGIN EXCLUSIVE").unwrap_err()));
        assert_eq!(owner(&widget), Owner::Agent);
        drop(agent);
        drop(widget);
        // A widget holds EXCLUSIVE: the Agent fails and cannot even read.
        let widget = open(&path);
        widget.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let agent = open(&path);
        assert!(busy(&agent.execute_batch("BEGIN IMMEDIATE").unwrap_err()));
        assert_eq!(owner(&agent), Owner::Widget);
        drop(widget);
        let _ = std::fs::remove_dir_all(dir);
    }
}
