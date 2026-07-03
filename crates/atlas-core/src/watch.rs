//! Watch-folder registry (table CRUD only — the daemon owns the actual
//! filesystem watchers and the incremental index they feed).

use std::path::{Path, PathBuf};

use rusqlite::{params, Connection};

use crate::error::{AtlasError, Result};
use crate::fsops;

#[derive(Debug)]
pub struct Watch {
    pub id: i64,
    pub root: PathBuf,
    pub recursive: bool,
    pub enabled: bool,
}

pub fn add(conn: &Connection, root: &Path, recursive: bool) -> Result<Watch> {
    let root = fsops::absolutize(root)?;
    if !root.is_dir() {
        return Err(AtlasError::NotFound(root));
    }
    conn.execute(
        "INSERT INTO watches (root, recursive, enabled) VALUES (?1, ?2, 1)
         ON CONFLICT(root) DO UPDATE SET recursive = excluded.recursive, enabled = 1",
        params![root.to_string_lossy(), recursive as i64],
    )?;
    let id: i64 = conn.query_row(
        "SELECT id FROM watches WHERE root = ?1",
        params![root.to_string_lossy()],
        |r| r.get(0),
    )?;
    Ok(Watch {
        id,
        root,
        recursive,
        enabled: true,
    })
}

pub fn remove(conn: &Connection, root: &Path) -> Result<()> {
    let root = fsops::absolutize(root)?;
    let n = conn.execute(
        "DELETE FROM watches WHERE root = ?1",
        params![root.to_string_lossy()],
    )?;
    if n == 0 {
        return Err(AtlasError::Other(format!(
            "no watch on {}",
            root.display()
        )));
    }
    Ok(())
}

pub fn list(conn: &Connection) -> Result<Vec<Watch>> {
    let mut stmt =
        conn.prepare("SELECT id, root, recursive, enabled FROM watches ORDER BY root")?;
    let rows = stmt.query_map([], |r| {
        Ok(Watch {
            id: r.get(0)?,
            root: PathBuf::from(r.get::<_, String>(1)?),
            recursive: r.get::<_, i64>(2)? != 0,
            enabled: r.get::<_, i64>(3)? != 0,
        })
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// Index bookkeeping used by the daemon's watcher event handler.
pub fn forget_path(conn: &Connection, path: &Path) -> Result<()> {
    let key = path.to_string_lossy();
    // The path itself, plus everything under it if it was a directory.
    conn.execute(
        "DELETE FROM files WHERE path = ?1 OR path LIKE ?1 || ? || '%'",
        params![key, std::path::MAIN_SEPARATOR.to_string()],
    )?;
    Ok(())
}
