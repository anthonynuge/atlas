//! Advisory locks stored in SQLite for portability. A lock on a path
//! blocks Atlas mutations of that path, anything under it, and any
//! ancestor operation that would sweep it up. Purely advisory: other
//! programs are not constrained.

use std::path::{Path, PathBuf};

use rusqlite::{params, Connection};

use crate::db::now;
use crate::error::{AtlasError, Result};
use crate::fsops;

#[derive(Debug)]
pub struct Lock {
    pub path: PathBuf,
    pub holder: String,
    pub acquired_at: String,
}

pub fn acquire(conn: &Connection, path: &Path, holder: &str) -> Result<()> {
    let path = fsops::absolutize(path)?;
    let inserted = conn.execute(
        "INSERT OR IGNORE INTO locks (path, holder, acquired_at) VALUES (?1, ?2, ?3)",
        params![path.to_string_lossy(), holder, now()],
    )?;
    if inserted == 0 {
        let existing: String = conn.query_row(
            "SELECT holder FROM locks WHERE path = ?1",
            params![path.to_string_lossy()],
            |r| r.get(0),
        )?;
        return Err(AtlasError::Other(format!(
            "{} is already locked by {existing}",
            path.display()
        )));
    }
    Ok(())
}

pub fn release(conn: &Connection, path: &Path) -> Result<()> {
    let path = fsops::absolutize(path)?;
    let removed = conn.execute(
        "DELETE FROM locks WHERE path = ?1",
        params![path.to_string_lossy()],
    )?;
    if removed == 0 {
        return Err(AtlasError::Other(format!(
            "no lock held on {}",
            path.display()
        )));
    }
    Ok(())
}

pub fn list(conn: &Connection) -> Result<Vec<Lock>> {
    let mut stmt =
        conn.prepare("SELECT path, holder, acquired_at FROM locks ORDER BY acquired_at")?;
    let rows = stmt.query_map([], |r| {
        Ok(Lock {
            path: PathBuf::from(r.get::<_, String>(0)?),
            holder: r.get(1)?,
            acquired_at: r.get(2)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// Error if `path`, an ancestor of it, or anything beneath it is locked.
/// `path` must already be absolute.
pub fn assert_unlocked(conn: &Connection, path: &Path) -> Result<()> {
    for lock in list(conn)? {
        if path.starts_with(&lock.path) || lock.path.starts_with(path) {
            return Err(AtlasError::Other(format!(
                "{} is protected by a lock on {} (held by {}); `atlas lock release` it first",
                path.display(),
                lock.path.display(),
                lock.holder
            )));
        }
    }
    Ok(())
}
