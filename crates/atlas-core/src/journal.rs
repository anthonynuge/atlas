//! Undo journal. Every mutating command is a *batch* of *operations*.
//! Each operation is journaled as `pending` before the filesystem is
//! touched and flipped to `done` after, so a crash can never leave an
//! unrecorded mutation. `undo` reverts the newest `done` batch by moving
//! each file from `dst_path` back to `src_path` in reverse order.

use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension};
use uuid::Uuid;

use crate::db::now;
use crate::error::{AtlasError, Result};
use crate::fsops;
use crate::hash::hash_file;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpType {
    /// Rename/move within the normal filesystem.
    Move,
    /// Move into the Atlas trash.
    Trash,
    /// Move out of the Atlas trash back to a normal location.
    Restore,
}

impl OpType {
    pub fn as_str(self) -> &'static str {
        match self {
            OpType::Move => "move",
            OpType::Trash => "trash",
            OpType::Restore => "restore",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "move" => Ok(OpType::Move),
            "trash" => Ok(OpType::Trash),
            "restore" => Ok(OpType::Restore),
            other => Err(AtlasError::Other(format!("unknown op type: {other}"))),
        }
    }
}

#[derive(Debug)]
pub struct Operation {
    pub id: i64,
    pub batch_id: String,
    pub op_type: OpType,
    pub src_path: PathBuf,
    pub dst_path: PathBuf,
    pub trash_id: Option<String>,
    pub file_hash: Option<String>,
}

/// Per-item outcome of a multi-file command. Errors on one item do not
/// abort the rest of the batch.
#[derive(Debug)]
pub struct ItemReport {
    pub path: PathBuf,
    pub outcome: std::result::Result<String, String>,
}

#[derive(Debug)]
pub struct BatchSummary {
    pub id: String,
    pub description: String,
    pub created_at: String,
    pub status: String,
    pub op_count: i64,
}

/// Start a new batch; returns its id.
pub fn begin_batch(conn: &Connection, description: &str) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    conn.execute(
        "INSERT INTO batches (id, description, created_at, status) VALUES (?1, ?2, ?3, 'done')",
        params![id, description, now()],
    )?;
    Ok(id)
}

/// Journal an operation as `pending` *before* performing it.
#[allow(clippy::too_many_arguments)]
pub fn record_pending(
    conn: &Connection,
    batch_id: &str,
    seq: i64,
    op_type: OpType,
    src: &Path,
    dst: &Path,
    trash_id: Option<&str>,
    file_hash: Option<&str>,
    file_size: Option<u64>,
) -> Result<i64> {
    conn.execute(
        "INSERT INTO operations (batch_id, seq, op_type, src_path, dst_path, trash_id, file_hash, file_size, status, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'pending', ?9)",
        params![
            batch_id,
            seq,
            op_type.as_str(),
            src.to_string_lossy(),
            dst.to_string_lossy(),
            trash_id,
            file_hash,
            file_size.map(|s| s as i64),
            now()
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Flip a pending operation to `done` after the filesystem move succeeded.
pub fn mark_done(conn: &Connection, op_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE operations SET status = 'done' WHERE id = ?1",
        params![op_id],
    )?;
    Ok(())
}

/// Flip a pending operation to `failed` (the filesystem move errored).
pub fn mark_failed(conn: &Connection, op_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE operations SET status = 'failed' WHERE id = ?1",
        params![op_id],
    )?;
    Ok(())
}

/// Settle a batch after all its operations ran: batches where nothing
/// actually succeeded become `failed` so `undo` never wastes a step on
/// them.
pub fn finish_batch(conn: &Connection, batch_id: &str) -> Result<()> {
    conn.execute(
        "UPDATE batches SET status = CASE
             WHEN EXISTS (SELECT 1 FROM operations WHERE batch_id = ?1 AND status = 'done')
             THEN 'done' ELSE 'failed' END
         WHERE id = ?1",
        params![batch_id],
    )?;
    Ok(())
}

/// Journal and perform a plain move/rename: record `pending`, hash the
/// source (files only), move, mark `done`. The standard path for every
/// non-trash mutation (bulk rename, organize, future AI-applied renames).
pub fn journaled_move(
    conn: &Connection,
    batch_id: &str,
    seq: i64,
    src: &Path,
    dst: &Path,
) -> Result<()> {
    let (hash, size) = if src.is_file() {
        let meta = std::fs::metadata(src)?;
        (Some(hash_file(src)?), Some(meta.len()))
    } else {
        (None, None)
    };
    let op_id = record_pending(
        conn,
        batch_id,
        seq,
        OpType::Move,
        src,
        dst,
        None,
        hash.as_deref(),
        size,
    )?;
    match crate::fsops::move_path(src, dst) {
        Ok(()) => {
            mark_done(conn, op_id)?;
            Ok(())
        }
        Err(e) => {
            mark_failed(conn, op_id)?;
            Err(e)
        }
    }
}

/// Most recent batches, newest first.
pub fn history(conn: &Connection, limit: usize) -> Result<Vec<BatchSummary>> {
    let mut stmt = conn.prepare(
        "SELECT b.id, b.description, b.created_at, b.status,
                (SELECT COUNT(*) FROM operations o WHERE o.batch_id = b.id)
         FROM batches b ORDER BY b.created_at DESC, b.rowid DESC LIMIT ?1",
    )?;
    let rows = stmt.query_map(params![limit as i64], |r| {
        Ok(BatchSummary {
            id: r.get(0)?,
            description: r.get(1)?,
            created_at: r.get(2)?,
            status: r.get(3)?,
            op_count: r.get(4)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// Undo the newest `count` batches that are still `done`.
/// Returns one human-readable report line per reverted batch.
pub fn undo(conn: &Connection, count: usize, force: bool) -> Result<Vec<String>> {
    let mut reports = Vec::new();
    for _ in 0..count {
        let batch: Option<(String, String)> = conn
            .query_row(
                "SELECT id, description FROM batches WHERE status = 'done'
                 ORDER BY created_at DESC, rowid DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((batch_id, description)) = batch else {
            if reports.is_empty() {
                return Err(AtlasError::NothingToUndo);
            }
            break;
        };

        let ops = load_ops(conn, &batch_id, "done")?;
        for op in &ops {
            revert_op(conn, op, force)?;
            conn.execute(
                "UPDATE operations SET status = 'undone', undone_at = ?1 WHERE id = ?2",
                params![now(), op.id],
            )?;
        }
        conn.execute(
            "UPDATE batches SET status = 'undone' WHERE id = ?1",
            params![batch_id],
        )?;
        reports.push(format!(
            "undid \"{description}\" ({} operation(s))",
            ops.len()
        ));
    }
    Ok(reports)
}

fn load_ops(conn: &Connection, batch_id: &str, status: &str) -> Result<Vec<Operation>> {
    let mut stmt = conn.prepare(
        "SELECT id, batch_id, op_type, src_path, dst_path, trash_id, file_hash
         FROM operations WHERE batch_id = ?1 AND status = ?2 ORDER BY seq DESC",
    )?;
    let rows = stmt.query_map(params![batch_id, status], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, Option<String>>(6)?,
        ))
    })?;
    let mut ops = Vec::new();
    for row in rows {
        let (id, batch_id, op_type, src, dst, trash_id, file_hash) = row?;
        ops.push(Operation {
            id,
            batch_id,
            op_type: OpType::parse(&op_type)?,
            src_path: PathBuf::from(src),
            dst_path: PathBuf::from(dst),
            trash_id,
            file_hash,
        });
    }
    Ok(ops)
}

/// Revert one operation: move the item from where the op left it
/// (`dst_path`) back to where it came from (`src_path`).
fn revert_op(conn: &Connection, op: &Operation, force: bool) -> Result<()> {
    let current = &op.dst_path;
    if !current.exists() {
        return Err(AtlasError::Other(format!(
            "cannot undo: {} no longer exists (was it moved or deleted outside atlas?)",
            current.display()
        )));
    }
    if !force {
        if let Some(expected) = &op.file_hash {
            if current.is_file() {
                let actual = hash_file(current)?;
                if &actual != expected {
                    return Err(AtlasError::HashMismatch {
                        path: current.clone(),
                        expected: expected.clone(),
                        actual,
                    });
                }
            }
        }
    }
    fsops::move_path(current, &op.src_path)?;

    // Keep the trash table consistent with where the item now lives.
    if let Some(trash_id) = &op.trash_id {
        match op.op_type {
            // Undoing a trash op puts the file back at its original path.
            OpType::Trash => conn.execute(
                "UPDATE trash_entries SET restored_at = ?1 WHERE id = ?2",
                params![now(), trash_id],
            )?,
            // Undoing a restore op puts the file back into the trash.
            OpType::Restore => conn.execute(
                "UPDATE trash_entries SET restored_at = NULL WHERE id = ?1",
                params![trash_id],
            )?,
            OpType::Move => 0,
        };
    }
    Ok(())
}
