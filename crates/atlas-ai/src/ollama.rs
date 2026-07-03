//! Ollama backend over localhost HTTP. The URL is validated to be
//! loopback — Atlas never talks to a non-local model server.

use serde_json::json;

use atlas_core::{AtlasError, Result};

use crate::TextModel;

pub struct OllamaClient {
    base_url: String,
    model: String,
    keep_alive: String,
}

impl OllamaClient {
    pub fn new(base_url: &str, model: &str, keep_alive: &str) -> Result<Self> {
        let host_ok = ["http://127.0.0.1", "http://localhost", "http://[::1]"]
            .iter()
            .any(|p| base_url.starts_with(p));
        if !host_ok {
            return Err(AtlasError::Other(format!(
                "refusing non-localhost model server: {base_url} (atlas is offline-only)"
            )));
        }
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            model: model.to_string(),
            keep_alive: keep_alive.to_string(),
        })
    }

    pub(crate) fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Quick reachability probe with a clear, actionable error.
    pub fn check(&self) -> Result<()> {
        ureq::get(&format!("{}/api/version", self.base_url))
            .timeout(std::time::Duration::from_secs(3))
            .call()
            .map_err(|_| {
                AtlasError::Other(format!(
                    "ollama not reachable at {} — start it with `ollama serve`",
                    self.base_url
                ))
            })?;
        Ok(())
    }
}

impl TextModel for OllamaClient {
    fn generate(&self, system: &str, prompt: &str) -> Result<String> {
        let response = ureq::post(&format!("{}/api/generate", self.base_url))
            .timeout(std::time::Duration::from_secs(300))
            .send_json(json!({
                "model": self.model,
                "system": system,
                "prompt": prompt,
                "stream": false,
                "keep_alive": self.keep_alive,
                "options": { "temperature": 0.2 },
            }))
            .map_err(|e| match e {
                ureq::Error::Status(code, resp) => AtlasError::Other(format!(
                    "ollama returned {code}: {}",
                    resp.into_string().unwrap_or_default()
                )),
                other => AtlasError::Other(format!(
                    "ollama not reachable at {} — start it with `ollama serve` ({other})",
                    self.base_url
                )),
            })?;
        let body: serde_json::Value = response
            .into_json()
            .map_err(|e| AtlasError::Other(format!("bad ollama response: {e}")))?;
        body.get("response")
            .and_then(|r| r.as_str())
            .map(|s| s.trim().to_string())
            .ok_or_else(|| AtlasError::Other("ollama response missing `response` field".into()))
    }

    fn id(&self) -> String {
        format!("ollama:{}", self.model)
    }
}

/// Embeddings via Ollama's /api/embed (batch) endpoint.
pub struct OllamaEmbedder {
    base_url: String,
    model: String,
    dim: usize,
}

impl OllamaEmbedder {
    /// Connects and embeds a probe string to learn the dimension.
    pub fn new(base_url: &str, model: &str) -> Result<Self> {
        let client = OllamaClient::new(base_url, model, "5m")?; // reuse URL validation
        let mut me = Self {
            base_url: client.base_url.clone(),
            model: model.to_string(),
            dim: 0,
        };
        let probe = me.embed_raw(&["dimension probe".to_string()])?;
        me.dim = probe
            .first()
            .map(|v| v.len())
            .filter(|d| *d > 0)
            .ok_or_else(|| AtlasError::Other("embedding model returned no vector".into()))?;
        Ok(me)
    }

    fn embed_raw(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let response = ureq::post(&format!("{}/api/embed", self.base_url))
            .timeout(std::time::Duration::from_secs(300))
            .send_json(json!({ "model": self.model, "input": texts }))
            .map_err(|e| match e {
                ureq::Error::Status(code, resp) => AtlasError::Other(format!(
                    "ollama embed returned {code}: {} (is the model pulled? `ollama pull {}`)",
                    resp.into_string().unwrap_or_default(),
                    self.model
                )),
                other => AtlasError::Other(format!(
                    "ollama not reachable at {} — start it with `ollama serve` ({other})",
                    self.base_url
                )),
            })?;
        let body: serde_json::Value = response
            .into_json()
            .map_err(|e| AtlasError::Other(format!("bad ollama response: {e}")))?;
        let embeddings = body
            .get("embeddings")
            .and_then(|e| e.as_array())
            .ok_or_else(|| AtlasError::Other("ollama response missing `embeddings`".into()))?;
        embeddings
            .iter()
            .map(|row| {
                row.as_array()
                    .map(|vals| {
                        vals.iter()
                            .map(|v| v.as_f64().unwrap_or(0.0) as f32)
                            .collect()
                    })
                    .ok_or_else(|| AtlasError::Other("malformed embedding row".into()))
            })
            .collect()
    }
}

impl crate::Embedder for OllamaEmbedder {
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        self.embed_raw(texts)
    }
    fn dim(&self) -> usize {
        self.dim
    }
    fn id(&self) -> String {
        format!("ollama:{}", self.model)
    }
}
