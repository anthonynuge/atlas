use std::path::PathBuf;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AtlasError {
    #[error("path not found: {0}")]
    NotFound(PathBuf),

    #[error("destination already exists: {0}")]
    DestinationExists(PathBuf),

    #[error("hash mismatch for {path}: file changed since the operation was journaled (expected {expected}, found {actual}); re-run with --force to override")]
    HashMismatch {
        path: PathBuf,
        expected: String,
        actual: String,
    },

    #[error("nothing to undo")]
    NothingToUndo,

    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, AtlasError>;
