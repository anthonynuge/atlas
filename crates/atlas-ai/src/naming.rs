//! AI filename suggestions: evidence (name, metadata, extracted text)
//! goes to a local model; suggestions come back as sanitized,
//! extension-preserving kebab-case names. Applying one is a normal
//! journaled rename — fully undoable.

use std::path::Path;

use rusqlite::Connection;

use atlas_core::{AtlasError, Result};

use crate::config::OcrSection;
use crate::{extract, TextModel};

const SYSTEM: &str = "You name files. Reply with ONLY a JSON array of short kebab-case \
file name stems (no extension, no directories, lowercase a-z 0-9 and hyphens, 3-8 words \
of content, most specific first). No prose, no markdown fences.";

/// Evidence string handed to the model.
pub fn build_evidence(conn: &Connection, ocr: &OcrSection, path: &Path) -> Result<String> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut evidence = format!("Current file name: {name}\n");
    match extract::text(conn, ocr, path) {
        Ok(extraction) => {
            let excerpt: String = extraction.content.chars().take(4000).collect();
            evidence.push_str(&format!(
                "Content ({} via {}):\n{excerpt}\n",
                extraction.kind, extraction.producer
            ));
        }
        Err(e) => {
            evidence.push_str(&format!("Content unavailable ({e}).\n"));
        }
    }
    Ok(evidence)
}

/// Ask for `count` name suggestions for `path`.
pub fn suggest(
    model: &dyn TextModel,
    conn: &Connection,
    ocr: &OcrSection,
    path: &Path,
    count: usize,
) -> Result<Vec<String>> {
    let evidence = build_evidence(conn, ocr, path)?;
    let prompt = format!(
        "{evidence}\nSuggest {count} alternative file name stems for this file, best first."
    );
    let raw = model.generate(SYSTEM, &prompt)?;
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    let stems = parse_suggestions(&raw);
    if stems.is_empty() {
        return Err(AtlasError::Other(format!(
            "model returned no usable names (raw output: {})",
            raw.chars().take(200).collect::<String>()
        )));
    }
    Ok(stems
        .into_iter()
        .take(count)
        .map(|s| format!("{s}{ext}"))
        .collect())
}

/// Tolerant parsing: proper JSON array preferred, falls back to lines/
/// bullets. Everything is sanitized either way.
pub fn parse_suggestions(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    // Try strict JSON first; real local models sometimes emit pseudo-JSON
    // (e.g. one bracketed name per line), so fall back to line parsing
    // whenever the JSON attempt yields nothing.
    let mut candidates: Vec<String> = find_json_array(raw)
        .and_then(|json| serde_json::from_str::<Vec<String>>(&json).ok())
        .unwrap_or_default();
    if candidates.is_empty() {
        candidates = raw
            .lines()
            .map(|l| l.trim().trim_start_matches(['-', '*', '•']).trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
    }
    for c in candidates {
        let s = sanitize_stem(&c);
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

fn find_json_array(raw: &str) -> Option<String> {
    let start = raw.find('[')?;
    let end = raw.rfind(']')?;
    (end > start).then(|| raw[start..=end].to_string())
}

/// Keep [a-z0-9-], collapse runs, trim, cap length. Strips any extension
/// the model added despite instructions.
pub fn sanitize_stem(s: &str) -> String {
    let stem = s.rsplit(['/', '\\']).next().unwrap_or(s);
    let stem = stem.split('.').next().unwrap_or(stem);
    let mut out = String::new();
    let mut last_dash = true; // suppress leading dashes
    for ch in stem.to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
        if out.len() >= 80 {
            break;
        }
    }
    out.trim_matches('-').to_string()
}
