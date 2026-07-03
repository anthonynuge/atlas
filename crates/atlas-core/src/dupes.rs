//! Duplicate detection. Exact dupes: size-bucket first, BLAKE3 only for
//! files sharing a size (hashes cached in the `files` table and reused
//! while size+mtime are unchanged). Near-dupes for images: perceptual
//! gradient hash grouped by Hamming distance with union-find.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use image_hasher::{HasherConfig, ImageHash};
use rusqlite::Connection;
use walkdir::WalkDir;

use crate::error::Result;
use crate::fsops;
use crate::hash::hash_file;
use crate::index;

#[derive(Debug)]
pub struct DupeGroup {
    /// "exact" (BLAKE3 identical) or "similar" (image phash within distance).
    pub kind: &'static str,
    pub size: Option<i64>,
    pub hash: String,
    pub paths: Vec<PathBuf>,
}

#[derive(Debug, Default)]
pub struct ScanReport {
    pub groups: Vec<DupeGroup>,
    pub scanned: usize,
    pub errors: Vec<String>,
}

const IMAGE_EXTS: [&str; 7] = ["jpg", "jpeg", "png", "webp", "bmp", "gif", "tiff"];
/// Max Hamming distance (of a 64-bit gradient hash) to call images similar.
const PHASH_THRESHOLD: u32 = 6;

pub fn scan(
    conn: &Connection,
    roots: &[PathBuf],
    min_size: u64,
    include_images: bool,
) -> Result<ScanReport> {
    let mut report = ScanReport::default();

    // Collect candidate files, bucketed by size.
    let mut by_size: HashMap<i64, Vec<PathBuf>> = HashMap::new();
    let mut images: Vec<PathBuf> = Vec::new();
    for root in roots {
        let root = fsops::absolutize(root)?;
        for entry in WalkDir::new(&root).follow_links(false) {
            let entry = match entry {
                Ok(e) => e,
                Err(e) => {
                    report.errors.push(e.to_string());
                    continue;
                }
            };
            if !entry.file_type().is_file() {
                continue;
            }
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            if size < min_size {
                continue;
            }
            let path = entry.into_path();
            report.scanned += 1;
            if include_images && is_image(&path) {
                images.push(path.clone());
            }
            by_size.entry(size as i64).or_default().push(path);
        }
    }

    // Exact dupes: hash only within same-size buckets of 2+.
    let mut by_hash: HashMap<String, (i64, Vec<PathBuf>)> = HashMap::new();
    for (size, paths) in by_size.into_iter().filter(|(_, p)| p.len() > 1) {
        for path in paths {
            match cached_blake3(conn, &path) {
                Ok(hash) => by_hash.entry(hash).or_insert((size, Vec::new())).1.push(path),
                Err(e) => report.errors.push(format!("{}: {e}", path.display())),
            }
        }
    }
    let mut exact: Vec<DupeGroup> = by_hash
        .into_iter()
        .filter(|(_, (_, paths))| paths.len() > 1)
        .map(|(hash, (size, mut paths))| {
            paths.sort();
            DupeGroup {
                kind: "exact",
                size: Some(size),
                hash,
                paths,
            }
        })
        .collect();
    exact.sort_by_key(|g| std::cmp::Reverse(g.size));
    report.groups.extend(exact);

    // Near-dup images by perceptual hash.
    if include_images && images.len() > 1 {
        images.sort();
        images.dedup();
        let mut hashes: Vec<(PathBuf, ImageHash)> = Vec::new();
        for path in &images {
            match cached_phash(conn, path) {
                Ok(Some(h)) => hashes.push((path.clone(), h)),
                Ok(None) => {}
                Err(e) => report.errors.push(format!("{}: {e}", path.display())),
            }
        }
        // Union-find over pairs within the threshold.
        let n = hashes.len();
        let mut parent: Vec<usize> = (0..n).collect();
        fn find(parent: &mut Vec<usize>, i: usize) -> usize {
            if parent[i] != i {
                let root = find(parent, parent[i]);
                parent[i] = root;
            }
            parent[i]
        }
        for i in 0..n {
            for j in (i + 1)..n {
                if hashes[i].1.dist(&hashes[j].1) <= PHASH_THRESHOLD {
                    let (a, b) = (find(&mut parent, i), find(&mut parent, j));
                    if a != b {
                        parent[a] = b;
                    }
                }
            }
        }
        let mut clusters: HashMap<usize, Vec<usize>> = HashMap::new();
        for i in 0..n {
            let root = find(&mut parent, i);
            clusters.entry(root).or_default().push(i);
        }
        // Exact-dupe groups already cover byte-identical images; only
        // report similarity clusters that add something beyond those.
        let exact_covered: std::collections::HashSet<PathBuf> = report
            .groups
            .iter()
            .flat_map(|g| g.paths.iter().cloned())
            .collect();
        let mut similar = Vec::new();
        for members in clusters.into_values().filter(|m| m.len() > 1) {
            let paths: Vec<PathBuf> = members.iter().map(|&i| hashes[i].0.clone()).collect();
            if paths.iter().all(|p| exact_covered.contains(p)) {
                continue;
            }
            similar.push(DupeGroup {
                kind: "similar",
                size: None,
                hash: hashes[members[0]].1.to_base64(),
                paths,
            });
        }
        report.groups.extend(similar);
    }

    Ok(report)
}

fn is_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| IMAGE_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// BLAKE3 via the files-table cache (valid while size+mtime unchanged).
fn cached_blake3(conn: &Connection, path: &Path) -> Result<String> {
    let (size, mtime) = index::stat(path)?;
    let row = index::ensure(conn, path, size, mtime)?;
    if let Some(hash) = row.blake3 {
        return Ok(hash);
    }
    let hash = hash_file(path)?;
    index::set_blake3(conn, row.id, &hash)?;
    Ok(hash)
}

/// Perceptual hash via the files-table cache. `None` if the image fails
/// to decode (corrupt or unsupported flavor).
fn cached_phash(conn: &Connection, path: &Path) -> Result<Option<ImageHash>> {
    let (size, mtime) = index::stat(path)?;
    let row = index::ensure(conn, path, size, mtime)?;
    if let Some(stored) = row.phash {
        if let Ok(h) = ImageHash::from_base64(&stored) {
            return Ok(Some(h));
        }
    }
    let img = match image::open(path) {
        Ok(img) => img,
        Err(_) => return Ok(None),
    };
    let hash = HasherConfig::new().to_hasher().hash_image(&img);
    index::set_phash(conn, row.id, &hash.to_base64())?;
    Ok(Some(hash))
}
