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
