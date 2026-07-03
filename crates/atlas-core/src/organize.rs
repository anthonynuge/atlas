//! Rule-based organizing: file the direct children of a directory into
//! subfolders by extension or by modification month. Plan is pure;
//! apply is one journaled batch, so `atlas undo` un-files everything.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use rusqlite::Connection;

use crate::error::{AtlasError, Result};
use crate::fsops;
use crate::journal::{self, ItemReport};
use crate::locks;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    /// Into `<ext>/` subfolders (lowercased; `no-extension/` fallback).
    Ext,
    /// Into `YYYY-MM/` subfolders from the file's mtime.
    Date,
}

#[derive(Debug)]
pub struct OrganizePlan {
    pub items: Vec<(PathBuf, PathBuf)>,
    pub conflicts: Vec<String>,
    pub skipped: usize,
}

pub fn plan(dir: &Path, rule: Rule) -> Result<OrganizePlan> {
    let dir = fsops::absolutize(dir)?;
    if !dir.is_dir() {
        return Err(AtlasError::NotFound(dir));
    }
    let mut items = Vec::new();
    let mut conflicts = Vec::new();
    let mut skipped = 0usize;

    let mut children: Vec<PathBuf> = fs::read_dir(&dir)?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    children.sort();

    for from in children {
        let subdir = match rule {
            Rule::Ext => from
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .unwrap_or_else(|| "no-extension".into()),
            Rule::Date => {
                let mtime = fs::metadata(&from)?.modified()?;
                let secs = mtime
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                let dt = time::OffsetDateTime::from_unix_timestamp(secs)
                    .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
                format!("{:04}-{:02}", dt.year(), u8::from(dt.month()))
            }
        };
        let to = dir.join(&subdir).join(from.file_name().expect("file has name"));
        if to == from {
            skipped += 1;
            continue;
        }
        if to.exists() {
            conflicts.push(format!(
                "{}: {subdir}/{} already exists",
                from.display(),
                to.file_name().unwrap_or_default().to_string_lossy()
            ));
            continue;
        }
        items.push((from, to));
    }

    Ok(OrganizePlan {
        items,
        conflicts,
        skipped,
    })
}

pub fn apply(conn: &Connection, dir: &Path, plan: &OrganizePlan) -> Result<Vec<ItemReport>> {
    if !plan.conflicts.is_empty() {
        return Err(AtlasError::Other(format!(
            "refusing to apply: {} conflict(s) — resolve them first (run without --apply to list)",
            plan.conflicts.len()
        )));
    }
    if plan.items.is_empty() {
        return Err(AtlasError::Other("nothing to organize".into()));
    }
    let batch_id = journal::begin_batch(
        conn,
        &format!("organize {} file(s) in {}", plan.items.len(), dir.display()),
    )?;
    let mut reports = Vec::new();
    for (seq, (from, to)) in plan.items.iter().enumerate() {
        let outcome = locks::assert_unlocked(conn, from)
            .and_then(|()| journal::journaled_move(conn, &batch_id, seq as i64, from, to))
            .map(|()| {
                let rel = to.strip_prefix(dir).unwrap_or(to);
                format!(
                    "{} -> {}",
                    from.file_name().unwrap_or_default().to_string_lossy(),
                    rel.display()
                )
            })
            .map_err(|e| e.to_string());
        reports.push(ItemReport {
            path: from.clone(),
            outcome,
        });
    }
    journal::finish_batch(conn, &batch_id)?;
    Ok(reports)
}
