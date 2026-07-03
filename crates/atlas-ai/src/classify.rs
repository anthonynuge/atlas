//! Document classification into the user's folder taxonomy. The model
//! must answer with exactly one configured label; fuzzy matching guards
//! against chatty outputs, and anything unmatchable is an error rather
//! than a guess.

use std::path::Path;

use rusqlite::{params, Connection};

use atlas_core::{db, index, AtlasError, Result};

use crate::config::OcrSection;
use crate::{naming, TextModel};

pub struct Classification {
    pub label: String,
    pub model: String,
}

pub fn classify(
    model: &dyn TextModel,
    conn: &Connection,
    ocr: &OcrSection,
    path: &Path,
    labels: &[String],
) -> Result<Classification> {
    if labels.is_empty() {
        return Err(AtlasError::Other(
            "no taxonomy labels configured; set [taxonomy] labels in config.toml or pass --labels"
                .into(),
        ));
    }
    let evidence = naming::build_evidence(conn, ocr, path)?;
    let system = format!(
        "You classify files into exactly one category. The only valid answers are: {}. \
         Reply with the single best category name and nothing else.",
        labels.join(", ")
    );
    let raw = model.generate(&system, &evidence)?;
    let label = match_label(&raw, labels).ok_or_else(|| {
        AtlasError::Other(format!(
            "model answer \"{}\" matches no label in [{}]",
            raw.chars().take(80).collect::<String>(),
            labels.join(", ")
        ))
    })?;

    // Persist on the file row.
    let (size, mtime) = index::stat(path)?;
    let row = index::ensure(conn, path, size, mtime)?;
    conn.execute(
        "INSERT INTO classifications (file_id, label, model, created_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(file_id) DO UPDATE SET
             label = excluded.label, model = excluded.model, created_at = excluded.created_at",
        params![row.id, label, model.id(), db::now()],
    )?;

    Ok(Classification {
        label,
        model: model.id(),
    })
}

/// Exact (case-insensitive) match, else the unique label contained in
/// the answer.
pub fn match_label(raw: &str, labels: &[String]) -> Option<String> {
    let answer = raw.trim().trim_matches(['"', '\'', '.', '`']).to_lowercase();
    for l in labels {
        if l.to_lowercase() == answer {
            return Some(l.clone());
        }
    }
    let contained: Vec<&String> = labels
        .iter()
        .filter(|l| answer.contains(&l.to_lowercase()))
        .collect();
    match contained.as_slice() {
        [one] => Some((*one).clone()),
        _ => None,
    }
}
