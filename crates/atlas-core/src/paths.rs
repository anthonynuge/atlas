use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{AtlasError, Result};

/// Resolved locations for Atlas state on disk.
#[derive(Debug, Clone)]
pub struct AtlasPaths {
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub trash_dir: PathBuf,
}

impl AtlasPaths {
    /// Resolve the data directory: `ATLAS_DATA_DIR` env var if set,
    /// otherwise the platform data dir (e.g. `%APPDATA%\atlas\data` on
    /// Windows, `~/.local/share/atlas` on Linux).
    pub fn resolve() -> Result<Self> {
        let data_dir = match std::env::var_os("ATLAS_DATA_DIR") {
            Some(dir) => PathBuf::from(dir),
            None => directories::ProjectDirs::from("dev", "atlas", "atlas")
                .map(|d| d.data_dir().to_path_buf())
                .ok_or_else(|| {
                    AtlasError::Other("cannot determine a data directory for this platform".into())
                })?,
        };
        Self::at(&data_dir)
    }

    /// Use an explicit data directory (tests, portable installs).
    pub fn at(data_dir: &Path) -> Result<Self> {
        let trash_dir = data_dir.join("trash");
        fs::create_dir_all(&trash_dir)?;
        Ok(Self {
            db_path: data_dir.join("atlas.db"),
            data_dir: data_dir.to_path_buf(),
            trash_dir,
        })
    }
}
