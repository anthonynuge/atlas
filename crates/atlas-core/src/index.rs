//! The `files` table: a cache of per-file facts (size, mtime, hashes,
//! mime) keyed by absolute path. Hashes are invalidated automatically
//! when size or mtime changes. Phase 2 watchers will keep this fresh;
//! until then it is populated lazily by dedup scans and `meta`.

use std::path::Path;
use std::time::UNIX_EPOCH;

use rusqlite::{params, Connection, OptionalExtension};

use crate::db::now;
use crate::error::Result;

#[derive(Debug)]
pub struct FileRow {
    pub id: i64,
    pub size: i64,
    pub mtime: i64,
    pub blake3: Option<String>,
    pub phash: Option<String>,
}

pub fn stat(path: &Path) -> Result<(i64, i64)> {
    let meta = std::fs::metadata(path)?;
    let mtime = meta
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    Ok((meta.len() as i64, mtime))
}

/// Insert or refresh the row for `path`. If size/mtime changed, cached
/// hashes are cleared. Returns the row as currently stored.
pub fn ensure(conn: &Connection, path: &Path, size: i64, mtime: i64) -> Result<FileRow> {
    let key = path.to_string_lossy();
    let existing: Option<FileRow> = conn
        .query_row(
            "SELECT id, size, mtime, blake3, phash FROM files WHERE path = ?1",
            params![key],
            |r| {
                Ok(FileRow {
                    id: r.get(0)?,
                    size: r.get(1)?,
                    mtime: r.get(2)?,
                    blake3: r.get(3)?,
                    phash: r.get(4)?,
                })
            },
        )
        .optional()?;

    match existing {
        Some(row) if row.size == size && row.mtime == mtime => Ok(row),
        Some(row) => {
            conn.execute(
                "UPDATE files SET size = ?1, mtime = ?2, blake3 = NULL, phash = NULL, indexed_at = ?3 WHERE id = ?4",
                params![size, mtime, now(), row.id],
            )?;
            Ok(FileRow {
                id: row.id,
                size,
                mtime,
                blake3: None,
                phash: None,
            })
        }
        None => {
            conn.execute(
                "INSERT INTO files (path, size, mtime, indexed_at) VALUES (?1, ?2, ?3, ?4)",
                params![key, size, mtime, now()],
            )?;
            Ok(FileRow {
                id: conn.last_insert_rowid(),
                size,
                mtime,
                blake3: None,
                phash: None,
            })
        }
    }
}

pub fn set_blake3(conn: &Connection, id: i64, hash: &str) -> Result<()> {
    conn.execute(
        "UPDATE files SET blake3 = ?1 WHERE id = ?2",
        params![hash, id],
    )?;
    Ok(())
}

pub fn set_phash(conn: &Connection, id: i64, phash: &str) -> Result<()> {
    conn.execute(
        "UPDATE files SET phash = ?1 WHERE id = ?2",
        params![phash, id],
    )?;
    Ok(())
}

pub fn set_mime(conn: &Connection, id: i64, mime: &str) -> Result<()> {
    conn.execute(
        "UPDATE files SET mime = ?1 WHERE id = ?2",
        params![mime, id],
    )?;
    Ok(())
}

/// Upsert an extracted metadata key/value for a file.
pub fn set_metadata(conn: &Connection, file_id: i64, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO file_metadata (file_id, key, value) VALUES (?1, ?2, ?3)
         ON CONFLICT(file_id, key) DO UPDATE SET value = excluded.value",
        params![file_id, key, value],
    )?;
    Ok(())
}
