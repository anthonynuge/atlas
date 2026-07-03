//! Bulk rename: a regex matched against each file *name* plus a
//! replacement template (`$1`, `${group}` capture syntax). Planning is
//! pure; nothing mutates until `apply`, and `apply` refuses to start if
//! the plan has any conflict — a bulk rename either applies cleanly as
//! one undoable batch or not at all.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use regex::Regex;
use rusqlite::Connection;

use crate::error::{AtlasError, Result};
use crate::fsops;
use crate::journal::{self, ItemReport};
use crate::locks;

#[derive(Debug)]
pub struct RenameItem {
    pub from: PathBuf,
    pub to: PathBuf,
}

#[derive(Debug)]
pub struct RenamePlan {
    pub items: Vec<RenameItem>,
    pub conflicts: Vec<String>,
    /// Files that were considered but did not match the pattern.
    pub skipped: usize,
}

/// Build a rename plan. `targets` may be files or directories
/// (directories contribute their direct child files).
pub fn plan(pattern: &str, template: &str, targets: &[PathBuf]) -> Result<RenamePlan> {
    let re = Regex::new(pattern)
        .map_err(|e| AtlasError::Other(format!("invalid pattern: {e}")))?;

    let mut files = Vec::new();
    for target in targets {
        let target = fsops::absolutize(target)?;
        if target.is_dir() {
            for entry in fs::read_dir(&target)? {
                let path = entry?.path();
                if path.is_file() {
                    files.push(path);
                }
            }
        } else if target.is_file() {
            files.push(target);
        } else {
            return Err(AtlasError::NotFound(target));
        }
    }
    files.sort();
    files.dedup();

    let mut items = Vec::new();
    let mut conflicts = Vec::new();
    let mut skipped = 0usize;
    // destination -> source, to catch two files mapping to one name
    let mut claimed: HashMap<PathBuf, PathBuf> = HashMap::new();

    for from in files {
        let name = from
            .file_name()
            .expect("plain files always have a name")
            .to_string_lossy()
            .into_owned();
        if !re.is_match(&name) {
            skipped += 1;
            continue;
        }
        let new_name = re.replace(&name, template).into_owned();
        if new_name == name {
            skipped += 1;
            continue;
        }
        if new_name.is_empty() {
            conflicts.push(format!("{}: template produces an empty name", from.display()));
            continue;
        }
        if new_name.contains(['/', '\\']) {
            conflicts.push(format!(
                "{}: new name \"{new_name}\" contains a path separator",
                from.display()
            ));
            continue;
        }
        let to = from.with_file_name(&new_name);
        let case_only = to.to_string_lossy().to_lowercase() == from.to_string_lossy().to_lowercase();
        if to.exists() && !case_only {
            conflicts.push(format!(
                "{} -> {new_name}: destination already exists",
                from.display()
            ));
            continue;
        }
        if let Some(other) = claimed.get(&to) {
            conflicts.push(format!(
                "{} and {} both rename to {new_name}",
                other.display(),
                from.display()
            ));
            continue;
        }
        claimed.insert(to.clone(), from.clone());
        items.push(RenameItem { from, to });
    }

    Ok(RenamePlan {
        items,
        conflicts,
        skipped,
    })
}

/// Execute a conflict-free plan as one journaled batch.
pub fn apply(conn: &Connection, plan: &RenamePlan) -> Result<Vec<ItemReport>> {
    if !plan.conflicts.is_empty() {
        return Err(AtlasError::Other(format!(
            "refusing to apply: {} conflict(s) — resolve them first (run without --apply to list)",
            plan.conflicts.len()
        )));
    }
    if plan.items.is_empty() {
        return Err(AtlasError::Other("nothing to rename".into()));
    }
    let batch_id = journal::begin_batch(conn, &format!("rename {} file(s)", plan.items.len()))?;
    let mut reports = Vec::new();
    for (seq, item) in plan.items.iter().enumerate() {
        let outcome = locks::assert_unlocked(conn, &item.from)
            .and_then(|()| journal::journaled_move(conn, &batch_id, seq as i64, &item.from, &item.to))
            .map(|()| {
                format!(
                    "{} -> {}",
                    item.from.display(),
                    item.to.file_name().unwrap_or_default().to_string_lossy()
                )
            })
            .map_err(|e| e.to_string());
        reports.push(ItemReport {
            path: item.from.clone(),
            outcome,
        });
    }
    journal::finish_batch(conn, &batch_id)?;
    Ok(reports)
}
