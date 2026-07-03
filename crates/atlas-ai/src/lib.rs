//! Atlas AI layer. Everything here is optional at runtime: deterministic
//! Atlas features never call into this crate. Backends are trait-based
//! so Ollama can be swapped (llama.cpp, a different server) without
//! touching callers. Network policy: localhost only, enforced.

pub mod classify;
pub mod config;
pub mod extract;
pub mod naming;
pub mod ollama;
pub mod search;
pub mod vision;

use atlas_core::Result;

/// A local text-generation model.
pub trait TextModel {
    /// One-shot generation; implementations should use low temperature.
    fn generate(&self, system: &str, prompt: &str) -> Result<String>;
    /// Identifier recorded in the db (e.g. "ollama:qwen2.5:7b").
    fn id(&self) -> String;
}

/// A local vision-language model.
pub trait VisionModel {
    /// Answer `prompt` about the image at `image_path`.
    fn describe(&self, image_path: &std::path::Path, prompt: &str) -> Result<String>;
    fn id(&self) -> String;
}

/// A local embedding model.
pub trait Embedder {
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
    /// Vector dimension (e.g. 768 for nomic-embed-text).
    fn dim(&self) -> usize;
    /// Identifier recorded in search_meta; changing it forces a rebuild.
    fn id(&self) -> String;
}
