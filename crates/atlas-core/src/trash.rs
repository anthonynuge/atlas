//! Atlas-managed trash. Files are moved (never copied-and-forgotten) into
//! `<data_dir>/trash/<uuid>/<original-name>` and tracked in `trash_entries`,
//! so restore always works regardless of platform recycle-bin quirks.
//! `empty` is the only irreversible operation in Atlas.

use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension};
use uuid::Uuid;

use crate::db::now;
use crate::error::{AtlasError, Result};
use crate::fsops;
use crate::hash::hash_file;
use crate::journal::{self, OpType};
use crate::paths::AtlasPaths;

#[derive(Debug)]
pub struct TrashEntry {
    pub id: String,
    pub original_path: PathBuf,
    pub trashed_path: PathBuf,
    pub file_hash: Option<String>,
    pub file_size: Option<i64>,
    pub is_dir: bool,
    pub trashed_at: String,
}

/// Per-item outcome of a multi-file command. Errors on one item do not
/// abort the rest of the batch.
#[derive(Debug)]
pub struct ItemReport {
    pub path: PathBuf,
    pub outcome: std::result::Result<String, String>,
}

/// Move each target into the trash, journaled as one batch.
pub fn put(conn: &Connection, paths: &AtlasPaths, targets: &[PathBuf]) -> Result<Vec<ItemReport>> {
    let batch_id = journal::begin_batch(conn, &format!("trash {} item(s)", targets.len()))?;
    let mut reports = Vec::new();
    for (seq, target) in targets.iter().enumerate() {
        let outcome = put_one(conn, paths, &batch_id, seq as i64, target);
        reports.push(ItemReport {
            path: target.clone(),
            outcome: outcome.map_err(|e| e.to_string()),
        });
    }
    Ok(reports)
}

fn put_one(
    conn: &Connection,
    paths: &AtlasPaths,
    batch_id: &str,
    seq: i64,
    target: &Path,
) -> Result<String> {
    let src = fsops::absolutize(target)?;
    if !src.exists() {
        return Err(AtlasError::NotFound(src));
    }
    if src.starts_with(&paths.data_dir) {
        return Err(AtlasError::Other(format!(
            "refusing to trash atlas's own data directory contents: {}",
            src.display()
        )));
    }

    let id = Uuid::new_v4().to_string();
    let name = src
        .file_name()
        .ok_or_else(|| AtlasError::Other(format!("path has no file name: {}", src.display())))?;
    let dest_dir = paths.trash_dir.join(&id);
    let dest = dest_dir.join(name);

    let is_dir = src.is_dir();
    let (file_hash, file_size) = if is_dir {
        (None, None)
    } else {
        let meta = fs::metadata(&src)?;
        (Some(hash_file(&src)?), Some(meta.len()))
    };

    let op_id = journal::record_pending(
        conn,
        batch_id,
        seq,
        OpType::Trash,
        &src,
        &dest,
        Some(&id),
        file_hash.as_deref(),
        file_size,
    )?;

    if let Err(e) = fsops::move_path(&src, &dest) {
        journal::mark_failed(conn, op_id)?;
        let _ = fs::remove_dir(&dest_dir); // best-effort cleanup of the empty uuid dir
        return Err(e);
    }
    journal::mark_done(conn, op_id)?;

    conn.execute(
        "INSERT INTO trash_entries (id, original_path, trashed_path, file_hash, file_size, is_dir, batch_id, trashed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            id,
            src.to_string_lossy(),
            dest.to_string_lossy(),
            file_hash,
            file_size.map(|s| s as i64),
            is_dir as i64,
            batch_id,
            now()
        ],
    )?;
    Ok(format!("trashed {} (id {})", src.display(), &id[..8]))
}

/// Entries currently in the trash (not restored), newest first.
pub fn list(conn: &Connection) -> Result<Vec<TrashEntry>> {
    let mut stmt = conn.prepare(
        "SELECT id, original_path, trashed_path, file_hash, file_size, is_dir, trashed_at
         FROM trash_entries WHERE restored_at IS NULL ORDER BY trashed_at DESC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(TrashEntry {
            id: r.get(0)?,
            original_path: PathBuf::from(r.get::<_, String>(1)?),
            trashed_path: PathBuf::from(r.get::<_, String>(2)?),
            file_hash: r.get(3)?,
            file_size: r.get(4)?,
            is_dir: r.get::<_, i64>(5)? != 0,
            trashed_at: r.get(6)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// Restore entries by id (any unambiguous prefix), or the most recent
/// entry if `ids` is empty. Journaled as one batch.
pub fn restore(conn: &Connection, paths: &AtlasPaths, ids: &[String]) -> Result<Vec<ItemReport>> {
    let entries = if ids.is_empty() {
        match newest_active(conn)? {
            Some(e) => vec![e],
            None => return Err(AtlasError::Other("trash is empty".into())),
        }
    } else {
        let mut out = Vec::new();
        for id in ids {
            out.push(find_by_prefix(conn, id)?);
        }
        out
    };

    let batch_id = journal::begin_batch(conn, &format!("restore {} item(s)", entries.len()))?;
    let mut reports = Vec::new();
    for (seq, entry) in entries.iter().enumerate() {
        let outcome = restore_one(conn, paths, &batch_id, seq as i64, entry);
        reports.push(ItemReport {
            path: entry.original_path.clone(),
            outcome: outcome.map_err(|e| e.to_string()),
        });
    }
    Ok(reports)
}

fn restore_one(
    conn: &Connection,
    paths: &AtlasPaths,
    batch_id: &str,
    seq: i64,
    entry: &TrashEntry,
) -> Result<String> {
    if entry.original_path.exists() {
        return Err(AtlasError::DestinationExists(entry.original_path.clone()));
    }
    let op_id = journal::record_pending(
        conn,
        batch_id,
        seq,
        OpType::Restore,
        &entry.trashed_path,
        &entry.original_path,
        Some(&entry.id),
        entry.file_hash.as_deref(),
        entry.file_size.map(|s| s as u64),
    )?;
    if let Err(e) = fsops::move_path(&entry.trashed_path, &entry.original_path) {
        journal::mark_failed(conn, op_id)?;
        return Err(e);
    }
    journal::mark_done(conn, op_id)?;
    conn.execute(
        "UPDATE trash_entries SET restored_at = ?1 WHERE id = ?2",
        params![now(), entry.id],
    )?;
    // The per-entry uuid dir is now empty; drop it quietly.
    if let Some(parent) = entry.trashed_path.parent() {
        if parent.starts_with(&paths.trash_dir) {
            let _ = fs::remove_dir(parent);
        }
    }
    Ok(format!("restored {}", entry.original_path.display()))
}

/// Permanently delete trashed items, optionally only those older than
/// `older_than_days`. THIS IS THE ONLY IRREVERSIBLE OPERATION IN ATLAS.
pub fn empty(
    conn: &Connection,
    paths: &AtlasPaths,
    older_than_days: Option<u64>,
) -> Result<usize> {
    let cutoff = older_than_days.map(|days| {
        (time::OffsetDateTime::now_utc() - time::Duration::days(days as i64))
            .format(&time::format_description::well_known::Rfc3339)
            .expect("RFC3339 formatting cannot fail for UTC")
    });

    let entries = list(conn)?;
    let mut purged = 0usize;
    for entry in entries {
        if let Some(cutoff) = &cutoff {
            // RFC 3339 UTC timestamps compare correctly as strings.
            if entry.trashed_at.as_str() >= cutoff.as_str() {
                continue;
            }
        }
        if entry.trashed_path.exists() {
            fsops::remove_path(&entry.trashed_path)?;
        }
        if let Some(parent) = entry.trashed_path.parent() {
            if parent.starts_with(&paths.trash_dir) {
                let _ = fs::remove_dir(parent);
            }
        }
        conn.execute(
            "DELETE FROM trash_entries WHERE id = ?1",
            params![entry.id],
        )?;
        purged += 1;
    }
    Ok(purged)
}

fn newest_active(conn: &Connection) -> Result<Option<TrashEntry>> {
    Ok(list(conn)?.into_iter().next())
}

fn find_by_prefix(conn: &Connection, prefix: &str) -> Result<TrashEntry> {
    let mut stmt = conn.prepare(
        "SELECT id, original_path, trashed_path, file_hash, file_size, is_dir, trashed_at
         FROM trash_entries WHERE restored_at IS NULL AND id LIKE ?1 || '%'",
    )?;
    let mut rows = stmt
        .query_map(params![prefix], |r| {
            Ok(TrashEntry {
                id: r.get(0)?,
                original_path: PathBuf::from(r.get::<_, String>(1)?),
                trashed_path: PathBuf::from(r.get::<_, String>(2)?),
                file_hash: r.get(3)?,
                file_size: r.get(4)?,
                is_dir: r.get::<_, i64>(5)? != 0,
                trashed_at: r.get(6)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    match rows.len() {
        0 => Err(AtlasError::Other(format!(
            "no trash entry matches id \"{prefix}\""
        ))),
        1 => Ok(rows.pop().expect("len checked")),
        n => Err(AtlasError::Other(format!(
            "id \"{prefix}\" is ambiguous ({n} matches); use more characters"
        ))),
    }
}

/// Doctor helper: pending operations indicate a crash mid-mutation.
pub fn pending_operations(conn: &Connection) -> Result<i64> {
    let n = conn
        .query_row(
            "SELECT COUNT(*) FROM operations WHERE status = 'pending'",
            [],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);
    Ok(n)
}
