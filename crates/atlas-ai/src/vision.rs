//! Screenshot/image understanding. Routing policy: many "screenshots"
//! are really documents, so if a configured OCR engine extracts solid
//! text we lead with that (fast, deterministic) and only fall back to
//! the VLM for genuinely visual content — or when the caller asks for a
//! caption explicitly. Captions are cached in `extractions` as
//! `vlm_caption`, which also makes images searchable via `atlas embed`.

use std::io::Read;
use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;

use atlas_core::{db, fsops, index, AtlasError, Result};

use crate::config::OcrSection;
use crate::VisionModel;

/// If OCR gets at least this many characters, the image is text-heavy
/// enough that OCR alone usually answers "what is this screenshot?".
const OCR_SUFFICIENT_CHARS: usize = 80;

pub struct Description {
    /// "ocr" or the vision model id.
    pub source: String,
    pub text: String,
}

/// Ollama vision backend (same /api/generate, plus base64 images).
pub struct OllamaVision {
    base_url: String,
    model: String,
    keep_alive: String,
}

impl OllamaVision {
    pub fn new(base_url: &str, model: &str, keep_alive: &str) -> Result<Self> {
        // Reuse the localhost guard from the text client.
        let client = crate::ollama::OllamaClient::new(base_url, model, keep_alive)?;
        Ok(Self {
            base_url: client.base_url().to_string(),
            model: model.to_string(),
            keep_alive: keep_alive.to_string(),
        })
    }
}

impl VisionModel for OllamaVision {
    fn describe(&self, image_path: &Path, prompt: &str) -> Result<String> {
        let mut bytes = Vec::new();
        std::fs::File::open(image_path)?.read_to_end(&mut bytes)?;
        if bytes.len() > 32 * 1024 * 1024 {
            return Err(AtlasError::Other(format!(
                "{} is too large for the vision path (>32MB)",
                image_path.display()
            )));
        }
        let b64 = base64_encode(&bytes);
        let response = ureq::post(&format!("{}/api/generate", self.base_url))
            .timeout(std::time::Duration::from_secs(600))
            .send_json(json!({
                "model": self.model,
                "prompt": prompt,
                "images": [b64],
                "stream": false,
                "keep_alive": self.keep_alive,
                "options": { "temperature": 0.2 },
            }))
            .map_err(|e| match e {
                ureq::Error::Status(code, resp) => AtlasError::Other(format!(
                    "ollama returned {code}: {} (is the vision model pulled? `ollama pull {}`)",
                    resp.into_string().unwrap_or_default(),
                    self.model
                )),
                other => AtlasError::Other(format!(
                    "ollama not reachable at {} ({other})",
                    self.base_url
                )),
            })?;
        let body: serde_json::Value = response
            .into_json()
            .map_err(|e| AtlasError::Other(format!("bad ollama response: {e}")))?;
        body.get("response")
            .and_then(|r| r.as_str())
            .map(|s| s.trim().to_string())
            .ok_or_else(|| AtlasError::Other("ollama response missing `response`".into()))
    }

    fn id(&self) -> String {
        format!("ollama:{}", self.model)
    }
}

/// Describe an image: OCR-first when it suffices, VLM otherwise.
/// `force_vlm` skips the OCR shortcut. Captions are cached.
pub fn describe(
    conn: &Connection,
    vlm: &dyn VisionModel,
    ocr: &OcrSection,
    path: &Path,
    force_vlm: bool,
) -> Result<Description> {
    let path = fsops::absolutize(path)?;
    let (size, mtime) = index::stat(&path)?;
    let row = index::ensure(conn, &path, size, mtime)?;

    // Cached caption for the unchanged file?
    let cached: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT content, model FROM extractions WHERE file_id = ?1 AND kind = 'vlm_caption'",
            params![row.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((text, model)) = cached {
        if !force_vlm || model.as_deref() == Some(&vlm.id()) {
            return Ok(Description {
                source: model.unwrap_or_else(|| "cache".into()),
                text,
            });
        }
    }

    // OCR shortcut for text-heavy screenshots.
    if !force_vlm {
        if let Ok(extraction) = crate::extract::text(conn, ocr, &path) {
            if extraction.kind == "ocr" && extraction.content.len() >= OCR_SUFFICIENT_CHARS {
                return Ok(Description {
                    source: "ocr".into(),
                    text: extraction.content,
                });
            }
        }
    }

    let caption = vlm.describe(
        &path,
        "Describe this image precisely and concisely: what is it, any visible text \
         (transcribe it), and anything that identifies what it is about. 2-4 sentences.",
    )?;
    conn.execute(
        "INSERT INTO extractions (file_id, kind, content, model, created_at)
         VALUES (?1, 'vlm_caption', ?2, ?3, ?4)
         ON CONFLICT(file_id, kind) DO UPDATE SET
             content = excluded.content, model = excluded.model, created_at = excluded.created_at",
        params![row.id, caption, vlm.id(), db::now()],
    )?;
    Ok(Description {
        source: vlm.id(),
        text: caption,
    })
}

/// Minimal base64 (standard alphabet, padded) to avoid another dep.
fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = u32::from_be_bytes([0, b[0], b[1], b[2]]);
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(super::base64_encode(b""), "");
        assert_eq!(super::base64_encode(b"f"), "Zg==");
        assert_eq!(super::base64_encode(b"fo"), "Zm8=");
        assert_eq!(super::base64_encode(b"foo"), "Zm9v");
        assert_eq!(super::base64_encode(b"foobar"), "Zm9vYmFy");
    }
}
