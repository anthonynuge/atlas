use std::path::Path;

use crate::error::Result;

/// BLAKE3 hash of a file, memory-mapped and multi-threaded for large files.
pub fn hash_file(path: &Path) -> Result<String> {
    let mut hasher = blake3::Hasher::new();
    hasher.update_mmap_rayon(path)?;
    Ok(hasher.finalize().to_hex().to_string())
}
