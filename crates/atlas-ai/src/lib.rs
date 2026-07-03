//! Atlas AI layer. Everything here is optional at runtime: deterministic
//! Atlas features never call into this crate. Backends are trait-based
//! so Ollama can be swapped (llama.cpp, a different server) without
//! touching callers. Network policy: localhost only, enforced.

pub mod classify;
pub mod config;
pub mod extract;
pub mod naming;
pub mod ollama;

use atlas_core::Result;

/// A local text-generation model.
pub trait TextModel {
    /// One-shot generation; implementations should use low temperature.
    fn generate(&self, system: &str, prompt: &str) -> Result<String>;
    /// Identifier recorded in the db (e.g. "ollama:qwen2.5:7b").
    fn id(&self) -> String;
}
