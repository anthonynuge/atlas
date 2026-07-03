use std::fs;
use std::path::Path;

use crate::error::{AtlasError, Result};

/// Move a file or directory, refusing to overwrite. Falls back to
/// copy+delete when `rename` fails (e.g. across volumes on Windows).
pub fn move_path(src: &Path, dst: &Path) -> Result<()> {
    if !src.exists() {
        return Err(AtlasError::NotFound(src.to_path_buf()));
    }
    if dst.exists() {
        // On case-insensitive filesystems a case-only rename (A.txt ->
        // a.txt) makes dst "exist" because it IS src; rename handles it.
        let same_file = fs::canonicalize(src)
            .ok()
            .zip(fs::canonicalize(dst).ok())
            .map(|(a, b)| a == b)
            .unwrap_or(false);
        if same_file {
            fs::rename(src, dst)?;
            return Ok(());
        }
        return Err(AtlasError::DestinationExists(dst.to_path_buf()));
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            copy_recursively(src, dst)?;
            remove_path(src)
        }
    }
}

/// Permanently delete a file or directory tree. Only the trash module may
/// call this (via `trash empty`); nothing else in Atlas hard-deletes.
pub fn remove_path(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn copy_recursively(src: &Path, dst: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if meta.is_dir() {
        fs::create_dir_all(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_recursively(&entry.path(), &dst.join(entry.file_name()))?;
        }
    } else {
        fs::copy(src, dst)?;
    }
    Ok(())
}

/// Absolute, normalized form of a user-supplied path (no symlink
/// resolution, no `\\?\` prefix noise on Windows).
pub fn absolutize(path: &Path) -> Result<std::path::PathBuf> {
    Ok(std::path::absolute(path)?)
}
