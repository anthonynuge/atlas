//! Content extraction: get text out of a file so models can reason about
//! it. Deterministic extractors first (plain text, embedded PDF text);
//! image OCR runs through a user-configured external command (tesseract,
//! a PaddleOCR worker script, ...). Results are cached in `extractions`
//! keyed by file id — re-extraction happens only when the file changes
//! (the files-table row is invalidated on size/mtime change, which
//! cascades here via file id reuse).

use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};

use atlas_core::{db, fsops, index, AtlasError, Result};

use crate::config::OcrSection;

/// Cap stored/prompted content; local models don't need a whole book.
const MAX_CHARS: usize = 20_000;

#[derive(Debug)]
pub struct Extraction {
    pub kind: &'static str,
    pub content: String,
    pub producer: String,
}

/// Extract text for `path`, consulting the cache first.
pub fn text(conn: &Connection, ocr: &OcrSection, path: &Path) -> Result<Extraction> {
    let path = fsops::absolutize(path)?;
    if !path.is_file() {
        return Err(AtlasError::NotFound(path));
    }
    let (size, mtime) = index::stat(&path)?;
    let row = index::ensure(conn, &path, size, mtime)?;

    if let Some(cached) = lookup(conn, row.id)? {
        return Ok(cached);
    }

    let mime = infer::get_from_path(&path)
        .ok()
        .flatten()
        .map(|t| t.mime_type().to_string())
        .unwrap_or_default();

    let extraction = if mime == "application/pdf" {
        pdf_text(&path)?
    } else if mime.starts_with("image/") {
        image_ocr(ocr, &path)?
    } else if mime.is_empty() || mime.starts_with("text/") {
        // No magic signature usually means plain text (txt/md/csv/code).
        plain_text(&path)?
    } else {
        return Err(AtlasError::Other(format!(
            "no text extractor for {mime} ({})",
            path.display()
        )));
    };

    store(conn, row.id, &extraction)?;
    Ok(extraction)
}

fn lookup(conn: &Connection, file_id: i64) -> Result<Option<Extraction>> {
    let found = conn
        .query_row(
            "SELECT kind, content, model FROM extractions WHERE file_id = ?1
             ORDER BY created_at DESC LIMIT 1",
            params![file_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .optional()?;
    Ok(found.map(|(kind, content, model)| Extraction {
        kind: match kind.as_str() {
            "pdf_text" => "pdf_text",
            "ocr" => "ocr",
            _ => "text",
        },
        content,
        producer: model.unwrap_or_default(),
    }))
}

fn store(conn: &Connection, file_id: i64, e: &Extraction) -> Result<()> {
    conn.execute(
        "INSERT INTO extractions (file_id, kind, content, model, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(file_id, kind) DO UPDATE SET
             content = excluded.content, model = excluded.model, created_at = excluded.created_at",
        params![file_id, e.kind, e.content, e.producer, db::now()],
    )?;
    Ok(())
}

fn truncate(mut s: String) -> String {
    if s.len() > MAX_CHARS {
        let mut cut = MAX_CHARS;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
        s.push_str("\n[truncated]");
    }
    s
}

fn plain_text(path: &Path) -> Result<Extraction> {
    let bytes = std::fs::read(path)?;
    if bytes.iter().take(1024).any(|&b| b == 0) {
        return Err(AtlasError::Other(format!(
            "{} looks binary; no text extractor applies",
            path.display()
        )));
    }
    Ok(Extraction {
        kind: "text",
        content: truncate(String::from_utf8_lossy(&bytes).into_owned()),
        producer: "raw".into(),
    })
}

fn pdf_text(path: &Path) -> Result<Extraction> {
    let doc = lopdf::Document::load(path)
        .map_err(|e| AtlasError::Other(format!("pdf parse failed: {e}")))?;
    let pages: Vec<u32> = doc.get_pages().keys().copied().collect();
    let text = doc
        .extract_text(&pages)
        .map_err(|e| AtlasError::Other(format!("pdf text extraction failed: {e}")))?;
    let cleaned = text.trim();
    if cleaned.is_empty() {
        return Err(AtlasError::Other(format!(
            "{} has no embedded text (scanned pdf?) — configure [ocr] command for image OCR",
            path.display()
        )));
    }
    Ok(Extraction {
        kind: "pdf_text",
        content: truncate(cleaned.to_string()),
        producer: "lopdf".into(),
    })
}

/// Run the configured OCR command with `{path}` substituted; stdout is
/// the recognized text. Examples: `tesseract {path} stdout -l eng`, or
/// `python worker/ocr_worker.py {path}` for PaddleOCR.
fn image_ocr(ocr: &OcrSection, path: &Path) -> Result<Extraction> {
    let Some(template) = &ocr.command else {
        return Err(AtlasError::Other(format!(
            "image OCR needs an external engine; set [ocr] command in config.toml \
             (e.g. \"tesseract {{path}} stdout -l eng\") for {}",
            path.display()
        )));
    };
    let rendered = template.replace("{path}", &path.to_string_lossy());
    let mut parts = rendered.split_whitespace();
    let program = parts
        .next()
        .ok_or_else(|| AtlasError::Other("[ocr] command is empty".into()))?;
    let output = std::process::Command::new(program)
        .args(parts)
        .output()
        .map_err(|e| AtlasError::Other(format!("ocr command failed to start: {e}")))?;
    if !output.status.success() {
        return Err(AtlasError::Other(format!(
            "ocr command failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if text.is_empty() {
        return Err(AtlasError::Other(format!(
            "ocr produced no text for {}",
            path.display()
        )));
    }
    Ok(Extraction {
        kind: "ocr",
        content: truncate(text),
        producer: program.to_string(),
    })
}
