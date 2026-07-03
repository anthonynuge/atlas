//! AI configuration from `<data_dir>/config.toml`. Absent file = defaults.
//!
//! ```toml
//! [ai]
//! ollama_url = "http://127.0.0.1:11434"
//! model = "qwen2.5:7b"
//! keep_alive = "30m"
//!
//! [ocr]
//! # optional external OCR command for images; {path} is substituted.
//! # command = "tesseract {path} stdout -l eng"
//!
//! [taxonomy]
//! labels = ["invoices", "receipts", "contracts", "screenshots", "notes"]
//! ```

use std::path::Path;

use serde::Deserialize;

use atlas_core::{AtlasError, Result};

pub const DEFAULT_OLLAMA_URL: &str = "http://127.0.0.1:11434";
pub const DEFAULT_MODEL: &str = "qwen2.5:7b";

#[derive(Debug, Deserialize, Default)]
pub struct Config {
    #[serde(default)]
    pub ai: AiSection,
    #[serde(default)]
    pub ocr: OcrSection,
    #[serde(default)]
    pub taxonomy: TaxonomySection,
}

pub const DEFAULT_EMBED_MODEL: &str = "nomic-embed-text";
/// Validated on this hardware: gemma4 variants either ignore images or
/// hallucinate; qwen2.5vl:7b describes and transcribes reliably.
pub const DEFAULT_VISION_MODEL: &str = "qwen2.5vl:7b";

#[derive(Debug, Deserialize)]
pub struct AiSection {
    #[serde(default = "default_url")]
    pub ollama_url: String,
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default = "default_embed_model")]
    pub embed_model: String,
    #[serde(default = "default_vision_model")]
    pub vision_model: String,
    #[serde(default = "default_keep_alive")]
    pub keep_alive: String,
}

fn default_embed_model() -> String {
    DEFAULT_EMBED_MODEL.into()
}
fn default_vision_model() -> String {
    DEFAULT_VISION_MODEL.into()
}

#[derive(Debug, Deserialize, Default)]
pub struct OcrSection {
    /// External OCR command template for images; `{path}` is replaced.
    pub command: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct TaxonomySection {
    #[serde(default)]
    pub labels: Vec<String>,
}

impl Default for AiSection {
    fn default() -> Self {
        Self {
            ollama_url: default_url(),
            model: default_model(),
            embed_model: default_embed_model(),
            vision_model: default_vision_model(),
            keep_alive: default_keep_alive(),
        }
    }
}

fn default_url() -> String {
    DEFAULT_OLLAMA_URL.into()
}
fn default_model() -> String {
    DEFAULT_MODEL.into()
}
fn default_keep_alive() -> String {
    "30m".into()
}

impl Config {
    pub fn load(data_dir: &Path) -> Result<Self> {
        let path = data_dir.join("config.toml");
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(&path)?;
        toml::from_str(&text)
            .map_err(|e| AtlasError::Other(format!("{}: {e}", path.display())))
    }
}
