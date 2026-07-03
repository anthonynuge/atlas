//! Semantic search over file contents and names, backed by sqlite-vec.
//!
//! Layout: `chunks` (text + file link) is a plain table; `vec_chunks`
//! is a vec0 virtual table whose rowid equals `chunks.id`. It is
//! created lazily because the dimension comes from the embedding model;
//! `search_meta` pins (model, dim) and a mismatch demands an explicit
//! `--force` rebuild rather than silently mixing vector spaces.

use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension};

use atlas_core::{fsops, index, AtlasError, Result};

use crate::config::OcrSection;
use crate::{extract, Embedder};

const CHUNK_CHARS: usize = 1200;
const MAX_CHUNKS_PER_FILE: usize = 16;

#[derive(Debug)]
pub struct Hit {
    pub path: PathBuf,
    pub score: f64,
    pub snippet: String,
}

#[derive(Debug, Default)]
pub struct EmbedReport {
    pub embedded: usize,
    pub skipped: usize,
    pub errors: Vec<String>,
}

/// Prepare the vector table for this embedder, enforcing model/dim pin.
pub fn ensure_ready(conn: &Connection, embedder: &dyn Embedder, force: bool) -> Result<()> {
    let pinned: Option<(String, String)> = conn
        .query_row(
            "SELECT
                (SELECT value FROM search_meta WHERE key = 'embed_model'),
                (SELECT value FROM search_meta WHERE key = 'embed_dim')",
            [],
            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()?
        .and_then(|(m, d)| m.zip(d));

    if let Some((model, dim)) = &pinned {
        let matches = *model == embedder.id() && *dim == embedder.dim().to_string();
        if matches && !force {
            return Ok(());
        }
        if !matches && !force {
            return Err(AtlasError::Other(format!(
                "search index was built with {model} (dim {dim}) but the configured embedder \
                 is {} (dim {}); re-run with --force to rebuild",
                embedder.id(),
                embedder.dim()
            )));
        }
        // Rebuild requested (or forced refresh with same model).
        conn.execute_batch(
            "DROP TABLE IF EXISTS vec_chunks;
             DELETE FROM chunks;
             DELETE FROM search_meta;
             UPDATE files SET embedded_mtime = NULL;",
        )?;
    }

    ensure_embedded_mtime_column(conn)?;
    conn.execute_batch(&format!(
        "CREATE VIRTUAL TABLE IF NOT EXISTS vec_chunks USING vec0(embedding float[{}]);",
        embedder.dim()
    ))?;
    conn.execute(
        "INSERT OR REPLACE INTO search_meta (key, value) VALUES ('embed_model', ?1), ('embed_dim', ?2)",
        params![embedder.id(), embedder.dim().to_string()],
    )?;
    Ok(())
}

/// `files.embedded_mtime` tracks which version of a file the chunks
/// describe. Added here (not a schema migration) so Phase 0–3 databases
/// upgrade transparently.
fn ensure_embedded_mtime_column(conn: &Connection) -> Result<()> {
    let has: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('files') WHERE name = 'embedded_mtime'",
        [],
        |r| r.get(0),
    )?;
    if has == 0 {
        conn.execute("ALTER TABLE files ADD COLUMN embedded_mtime INTEGER", [])?;
    }
    Ok(())
}

/// Embed one file (name + extractable content) if it is new or changed.
pub fn embed_file(
    conn: &Connection,
    embedder: &dyn Embedder,
    ocr: &OcrSection,
    path: &Path,
) -> Result<bool> {
    let path = fsops::absolutize(path)?;
    let (size, mtime) = index::stat(&path)?;
    let row = index::ensure(conn, &path, size, mtime)?;

    let current: Option<i64> = conn.query_row(
        "SELECT embedded_mtime FROM files WHERE id = ?1",
        params![row.id],
        |r| r.get(0),
    )?;
    if current == Some(mtime) {
        return Ok(false); // up to date
    }

    // Name chunk always; content chunks when extractable.
    let mut texts: Vec<(String, String)> = vec![(
        "name".into(),
        format!("file name: {}", path.file_name().unwrap_or_default().to_string_lossy()),
    )];
    if let Ok(extraction) = extract::text(conn, ocr, &path) {
        for piece in chunk_text(&extraction.content) {
            texts.push(("content".into(), piece));
        }
    }

    let vectors = embedder.embed(&texts.iter().map(|(_, t)| t.clone()).collect::<Vec<_>>())?;
    if vectors.len() != texts.len() {
        return Err(AtlasError::Other(format!(
            "embedder returned {} vectors for {} inputs",
            vectors.len(),
            texts.len()
        )));
    }

    // Replace this file's chunks atomically-enough (single connection).
    let old_ids: Vec<i64> = {
        let mut stmt = conn.prepare("SELECT id FROM chunks WHERE file_id = ?1")?;
        let ids = stmt
            .query_map(params![row.id], |r| r.get(0))?
            .collect::<std::result::Result<Vec<i64>, _>>()?;
        ids
    };
    for id in old_ids {
        conn.execute("DELETE FROM vec_chunks WHERE rowid = ?1", params![id])?;
    }
    conn.execute("DELETE FROM chunks WHERE file_id = ?1", params![row.id])?;

    for (seq, ((source, text), vector)) in texts.iter().zip(vectors.iter()).enumerate() {
        conn.execute(
            "INSERT INTO chunks (file_id, source, seq, text) VALUES (?1, ?2, ?3, ?4)",
            params![row.id, source, seq as i64, text],
        )?;
        let chunk_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO vec_chunks (rowid, embedding) VALUES (?1, ?2)",
            params![chunk_id, serde_json::to_string(vector).expect("f32 vec serializes")],
        )?;
    }
    conn.execute(
        "UPDATE files SET embedded_mtime = ?1 WHERE id = ?2",
        params![mtime, row.id],
    )?;
    Ok(true)
}

/// Embed every file under the given paths (files or directories).
pub fn embed_paths(
    conn: &Connection,
    embedder: &dyn Embedder,
    ocr: &OcrSection,
    targets: &[PathBuf],
) -> Result<EmbedReport> {
    let mut report = EmbedReport::default();
    for target in targets {
        let target = fsops::absolutize(target)?;
        let files: Vec<PathBuf> = if target.is_dir() {
            walkdir_files(&target)
        } else {
            vec![target]
        };
        for file in files {
            match embed_file(conn, embedder, ocr, &file) {
                Ok(true) => report.embedded += 1,
                Ok(false) => report.skipped += 1,
                Err(e) => report.errors.push(format!("{}: {e}", file.display())),
            }
        }
    }
    Ok(report)
}

fn walkdir_files(root: &Path) -> Vec<PathBuf> {
    walkdir::WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .map(|e| e.into_path())
        .collect()
}

/// Natural-language search: best `top` files by cosine-ish distance.
pub fn search(conn: &Connection, embedder: &dyn Embedder, query: &str, top: usize) -> Result<Vec<Hit>> {
    let vector = embedder
        .embed(&[query.to_string()])?
        .into_iter()
        .next()
        .ok_or_else(|| AtlasError::Other("embedder returned nothing for the query".into()))?;
    knn(conn, &vector, top, None)
}

/// Files similar to `path`: mean of its chunk vectors, self excluded.
pub fn similar(conn: &Connection, path: &Path, top: usize) -> Result<Vec<Hit>> {
    let path = fsops::absolutize(path)?;
    let file_id: Option<i64> = conn
        .query_row(
            "SELECT id FROM files WHERE path = ?1 AND embedded_mtime IS NOT NULL",
            params![path.to_string_lossy()],
            |r| r.get(0),
        )
        .optional()?;
    let Some(file_id) = file_id else {
        return Err(AtlasError::Other(format!(
            "{} is not in the search index; run `atlas embed` on it first",
            path.display()
        )));
    };

    // Mean of stored chunk vectors (raw f32 little-endian blobs).
    let mut stmt = conn.prepare(
        "SELECT v.embedding FROM vec_chunks v
         JOIN chunks c ON c.id = v.rowid WHERE c.file_id = ?1",
    )?;
    let blobs: Vec<Vec<u8>> = stmt
        .query_map(params![file_id], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    if blobs.is_empty() {
        return Err(AtlasError::Other("file has no stored vectors".into()));
    }
    let dim = blobs[0].len() / 4;
    let mut mean = vec![0f32; dim];
    for blob in &blobs {
        for (i, bytes) in blob.chunks_exact(4).enumerate() {
            mean[i] += f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        }
    }
    for v in &mut mean {
        *v /= blobs.len() as f32;
    }
    knn(conn, &mean, top, Some(file_id))
}

fn knn(
    conn: &Connection,
    vector: &[f32],
    top: usize,
    exclude_file: Option<i64>,
) -> Result<Vec<Hit>> {
    // Over-fetch chunk hits, then keep the best chunk per file.
    let k = (top.max(1) * 8).min(200);
    let mut stmt = conn.prepare(
        "SELECT c.file_id, f.path, c.text, v.distance
         FROM vec_chunks v
         JOIN chunks c ON c.id = v.rowid
         JOIN files f ON f.id = c.file_id
         WHERE v.embedding MATCH ?1 AND k = ?2
         ORDER BY v.distance",
    )?;
    let rows = stmt.query_map(
        params![serde_json::to_string(vector).expect("serializes"), k as i64],
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, f64>(3)?,
            ))
        },
    )?;

    let mut hits: Vec<Hit> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for row in rows {
        let (file_id, path, text, distance) = row?;
        if Some(file_id) == exclude_file || !seen.insert(file_id) {
            continue;
        }
        let snippet: String = text.chars().take(160).collect::<String>().replace('\n', " ");
        hits.push(Hit {
            path: PathBuf::from(path),
            score: distance,
            snippet,
        });
        if hits.len() >= top {
            break;
        }
    }
    Ok(hits)
}

/// Paragraph-friendly chunking with a hard cap per file.
pub fn chunk_text(text: &str) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    for para in text.split("\n\n") {
        if current.len() + para.len() > CHUNK_CHARS && !current.is_empty() {
            chunks.push(std::mem::take(&mut current));
            if chunks.len() >= MAX_CHUNKS_PER_FILE {
                return chunks;
            }
        }
        // A single huge paragraph still gets split.
        for piece in split_hard(para, CHUNK_CHARS) {
            if current.len() + piece.len() > CHUNK_CHARS && !current.is_empty() {
                chunks.push(std::mem::take(&mut current));
                if chunks.len() >= MAX_CHUNKS_PER_FILE {
                    return chunks;
                }
            }
            if !current.is_empty() {
                current.push_str("\n\n");
            }
            current.push_str(&piece);
        }
    }
    if !current.trim().is_empty() {
        chunks.push(current);
    }
    chunks
}

fn split_hard(s: &str, max: usize) -> Vec<String> {
    if s.len() <= max {
        return vec![s.to_string()];
    }
    let mut out = Vec::new();
    let mut buf = String::new();
    for word in s.split_whitespace() {
        if buf.len() + word.len() + 1 > max && !buf.is_empty() {
            out.push(std::mem::take(&mut buf));
        }
        if !buf.is_empty() {
            buf.push(' ');
        }
        buf.push_str(word);
    }
    if !buf.is_empty() {
        out.push(buf);
    }
    out
}
