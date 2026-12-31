//! Pluggable embedding providers and configuration for the Bridge Project Memory System.
//!
//! Default configuration targets a local `Ollama` instance (`http://127.0.0.1:11434`,
//! `nomic-embed-text`, 768 dimensions) and gracefully degrades to lexical-only retrieval whenever
//! the configured embedding backend is unavailable.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bridge_core::{BridgeError, BridgeResult, ProjectMemory, ProjectMemorySettings, l2_normalize};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

/// Default embedding provider name.
pub const DEFAULT_EMBEDDING_PROVIDER: &str = "ollama";
/// Default local `Ollama` HTTP base URL.
pub const DEFAULT_OLLAMA_BASE_URL: &str = "http://127.0.0.1:11434";
/// Default `Ollama` embedding model identifier.
pub const DEFAULT_OLLAMA_MODEL: &str = "nomic-embed-text";
/// Default embedding dimensionality for `nomic-embed-text`.
pub const DEFAULT_EMBEDDING_DIMENSIONS: usize = 768;
/// Default HTTP request timeout in milliseconds for embedding requests.
pub const DEFAULT_EMBEDDING_TIMEOUT_MS: u64 = 8_000;
/// Default number of texts sent in a single background embedding batch.
pub const DEFAULT_EMBEDDING_BATCH_SIZE: usize = 16;
/// Default Gemini API base URL when `provider = "gemini"` without a custom `base_url`.
pub const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com";
/// Default Gemini API key environment variable name.
pub const DEFAULT_GEMINI_API_KEY_ENV: &str = "GEMINI_API_KEY";
/// Default Gemini embedding model identifier when switching a project to `gemini` without a model override.
pub const DEFAULT_GEMINI_MODEL: &str = "text-embedding-004";
/// Default embedding dimensionality for `text-embedding-004`.
pub const DEFAULT_GEMINI_DIMENSIONS: usize = 768;
/// Default `OpenAI` API base URL when `provider = "openai"` without a custom `base_url`.
pub const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com";
/// Default `OpenAI` API key environment variable name.
pub const DEFAULT_OPENAI_API_KEY_ENV: &str = "OPENAI_API_KEY";
/// Default `OpenAI` embedding model identifier when switching a project to `openai` without a model override.
pub const DEFAULT_OPENAI_MODEL: &str = "text-embedding-3-small";
/// Default embedding dimensionality for `text-embedding-3-small`.
pub const DEFAULT_OPENAI_DIMENSIONS: usize = 1_536;

/// Environment variable overriding the default embedding provider.
pub const ENV_MEMORY_EMBEDDING_PROVIDER: &str = "BRIDGE_MEMORY_EMBEDDING_PROVIDER";
/// Environment variable overriding the embedding endpoint base URL.
pub const ENV_MEMORY_EMBEDDING_URL: &str = "BRIDGE_MEMORY_EMBEDDING_URL";
/// Environment variable overriding the default embedding model.
pub const ENV_MEMORY_EMBEDDING_MODEL: &str = "BRIDGE_MEMORY_EMBEDDING_MODEL";
/// Environment variable naming the env var holding an optional provider API key.
pub const ENV_MEMORY_EMBEDDING_API_KEY_ENV: &str = "BRIDGE_MEMORY_EMBEDDING_API_KEY_ENV";
/// Environment variable overriding the expected embedding dimensionality.
pub const ENV_MEMORY_EMBEDDING_DIMENSIONS: &str = "BRIDGE_MEMORY_EMBEDDING_DIMENSIONS";
/// Environment variable overriding the embedding request timeout in milliseconds.
pub const ENV_MEMORY_EMBEDDING_TIMEOUT_MS: &str = "BRIDGE_MEMORY_EMBEDDING_TIMEOUT_MS";
/// Environment variable overriding the background embedder batch size.
pub const ENV_MEMORY_EMBEDDING_BATCH_SIZE: &str = "BRIDGE_MEMORY_EMBEDDING_BATCH_SIZE";

const HEALTH_CACHE_TTL: Duration = Duration::from_secs(30);
const MAX_HEALTH_TIMEOUT: Duration = Duration::from_millis(2_500);
pub(crate) const MAX_EMBEDDING_INPUT_CHARS: usize = 6_000;
const MIN_BATCH_SIZE: usize = 1;
const MAX_BATCH_SIZE: usize = 64;

/// Health snapshot returned by [`EmbeddingProvider::health_check`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddingHealth {
    /// Whether the provider is currently reachable and ready to embed texts.
    pub available: bool,
    /// Canonical provider name (e.g. `"ollama"`, `"openai"`, `"gemini"`, `"none"`).
    pub provider: String,
    /// Active model name, when configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Expected output dimensionality when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<usize>,
    /// Optional human-readable reason when unavailable or running in lexical fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl EmbeddingHealth {
    fn ok(provider: &str, model: &str, dims: usize) -> Self {
        Self {
            available: true,
            provider: provider.to_string(),
            model: (!model.is_empty()).then(|| model.to_string()),
            dimensions: (dims > 0).then_some(dims),
            reason: None,
        }
    }

    fn unavailable(provider: &str, model: &str, dims: usize, reason: impl Into<String>) -> Self {
        Self {
            available: false,
            provider: provider.to_string(),
            model: (!model.is_empty()).then(|| model.to_string()),
            dimensions: (dims > 0).then_some(dims),
            reason: Some(reason.into()),
        }
    }
}

/// Configuration for the Hub's default project-memory embedding backend.
///
/// Deserializable from `TOML` (e.g. `[memory.embeddings]`), environment variables, or CLI flags.
/// `api_key_env` holds only the **name** of an environment variable — never the secret value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EmbeddingConfig {
    /// Provider kind (`"ollama"`, `"openai"`, `"openai_compat"`, `"local_http"`, `"gemini"`, `"none"`/`"lexical"`).
    pub provider: String,
    /// Base HTTP URL of the embedding endpoint.
    pub base_url: String,
    /// Model identifier sent to the embedding provider.
    pub model: String,
    /// Expected output vector dimensionality.
    pub dimensions: usize,
    /// Per-request HTTP timeout in milliseconds.
    pub timeout_ms: u64,
    /// Optional environment variable name holding a Bearer/API key (never a raw key).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    /// Maximum texts embedded per background worker batch (`1..=64`).
    pub batch_size: usize,
}

impl Default for EmbeddingConfig {
    fn default() -> Self {
        Self {
            provider: DEFAULT_EMBEDDING_PROVIDER.to_string(),
            base_url: DEFAULT_OLLAMA_BASE_URL.to_string(),
            model: DEFAULT_OLLAMA_MODEL.to_string(),
            dimensions: DEFAULT_EMBEDDING_DIMENSIONS,
            timeout_ms: DEFAULT_EMBEDDING_TIMEOUT_MS,
            api_key_env: None,
            batch_size: DEFAULT_EMBEDDING_BATCH_SIZE,
        }
    }
}

impl EmbeddingConfig {
    /// Returns a configuration explicitly disabling vector embeddings (lexical-only fallback).
    #[must_use]
    pub fn lexical_only() -> Self {
        Self {
            provider: "none".to_string(),
            base_url: String::new(),
            model: String::new(),
            dimensions: 0,
            timeout_ms: DEFAULT_EMBEDDING_TIMEOUT_MS,
            api_key_env: None,
            batch_size: DEFAULT_EMBEDDING_BATCH_SIZE,
        }
    }

    /// Loads default [`EmbeddingConfig`] overlaid with `BRIDGE_MEMORY_EMBEDDING_*` environment variables.
    #[must_use]
    pub fn from_env() -> Self {
        let mut cfg = Self::default();
        if let Some(provider) = non_empty_env(ENV_MEMORY_EMBEDDING_PROVIDER) {
            cfg.provider = provider.to_ascii_lowercase();
        }
        if let Some(base_url) = non_empty_env(ENV_MEMORY_EMBEDDING_URL) {
            cfg.base_url = base_url;
        }
        if let Some(model) = non_empty_env(ENV_MEMORY_EMBEDDING_MODEL) {
            cfg.model = model;
        }
        if let Some(key_env) = non_empty_env(ENV_MEMORY_EMBEDDING_API_KEY_ENV) {
            cfg.api_key_env = Some(key_env);
        }
        if let Some(dims) =
            non_empty_env(ENV_MEMORY_EMBEDDING_DIMENSIONS).and_then(|v| v.parse::<usize>().ok())
        {
            cfg.dimensions = dims;
        }
        if let Some(ms) =
            non_empty_env(ENV_MEMORY_EMBEDDING_TIMEOUT_MS).and_then(|v| v.parse::<u64>().ok())
        {
            cfg.timeout_ms = ms;
        }
        if let Some(bs) =
            non_empty_env(ENV_MEMORY_EMBEDDING_BATCH_SIZE).and_then(|v| v.parse::<usize>().ok())
        {
            cfg.batch_size = bs;
        }
        cfg
    }

    /// Returns a copy of this configuration with optional per-project provider/model overrides.
    #[must_use]
    pub fn with_project_overrides(
        &self,
        provider_override: Option<&str>,
        model_override: Option<&str>,
    ) -> Self {
        let mut next = self.clone();
        let explicit_model = model_override.map(str::trim).filter(|s| !s.is_empty());
        if let Some(provider) = provider_override.map(str::trim).filter(|s| !s.is_empty()) {
            let lower = provider.to_ascii_lowercase();
            if lower != next.provider.to_ascii_lowercase() {
                next.provider = lower;
                let default_url = next.base_url.trim().is_empty()
                    || matches!(
                        next.base_url.trim_end_matches('/'),
                        DEFAULT_OLLAMA_BASE_URL | DEFAULT_OPENAI_BASE_URL | DEFAULT_GEMINI_BASE_URL
                    );
                let default_api_key_env = next.api_key_env.as_deref().is_none_or(|env| {
                    env == DEFAULT_OPENAI_API_KEY_ENV || env == DEFAULT_GEMINI_API_KEY_ENV
                });
                match next.provider.as_str() {
                    "gemini" => {
                        if default_url {
                            next.base_url = DEFAULT_GEMINI_BASE_URL.to_string();
                        }
                        if default_api_key_env {
                            next.api_key_env = Some(DEFAULT_GEMINI_API_KEY_ENV.to_string());
                        }
                        if explicit_model.is_none() {
                            next.model = DEFAULT_GEMINI_MODEL.to_string();
                            next.dimensions = DEFAULT_GEMINI_DIMENSIONS;
                        }
                    }
                    "openai" => {
                        if default_url {
                            next.base_url = DEFAULT_OPENAI_BASE_URL.to_string();
                        }
                        if default_api_key_env {
                            next.api_key_env = Some(DEFAULT_OPENAI_API_KEY_ENV.to_string());
                        }
                        if explicit_model.is_none() {
                            next.model = DEFAULT_OPENAI_MODEL.to_string();
                            next.dimensions = DEFAULT_OPENAI_DIMENSIONS;
                        }
                    }
                    "ollama" => {
                        if default_url {
                            next.base_url = DEFAULT_OLLAMA_BASE_URL.to_string();
                        }
                        if default_api_key_env {
                            next.api_key_env = None;
                        }
                        if explicit_model.is_none() {
                            next.model = DEFAULT_OLLAMA_MODEL.to_string();
                            next.dimensions = DEFAULT_EMBEDDING_DIMENSIONS;
                        }
                    }
                    "none" | "lexical" | "disabled" | "off" if explicit_model.is_none() => {
                        next.model.clear();
                        next.dimensions = 0;
                    }
                    _ => {}
                }
            }
        }
        if let Some(model) = explicit_model {
            next.model = model.to_string();
        }
        next
    }

    /// Effective timeout clamped to a sane range (`500ms..=60s`).
    #[must_use]
    pub fn effective_timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms.clamp(500, 60_000))
    }

    /// Effective background worker batch size clamped to `1..=64`.
    #[must_use]
    pub fn effective_batch_size(&self) -> usize {
        self.batch_size.clamp(MIN_BATCH_SIZE, MAX_BATCH_SIZE)
    }
}

/// Pluggable dense text-embedding provider contract.
#[async_trait]
pub trait EmbeddingProvider: Send + Sync {
    /// Canonical provider identifier (e.g. `"ollama"`, `"openai"`, `"gemini"`, `"none"`).
    fn name(&self) -> &str;

    /// Active model identifier (empty when lexical-only).
    fn model(&self) -> &str;

    /// Expected vector dimensionality (`0` when lexical-only or dynamic).
    fn dimensions(&self) -> usize;

    /// Returns `true` when this provider represents lexical-only fallback with no vector backend.
    fn is_lexical_only(&self) -> bool {
        false
    }

    /// Computes L2-normalized dense embeddings for `texts` in input order.
    ///
    /// # Errors
    /// Returns [`BridgeError::Connector`] on transport/API failures or malformed responses.
    async fn embed_batch(&self, texts: &[String]) -> BridgeResult<Vec<Vec<f32>>>;

    /// Probes or returns cached backend readiness without stalling recall turns.
    async fn health_check(&self) -> EmbeddingHealth;
}

/// Builds a concise, bounded text representation of a [`ProjectMemory`] for dense embedding.
#[must_use]
pub fn format_memory_for_embedding(memory: &ProjectMemory) -> String {
    let mut out = String::new();
    out.push_str(memory.title.trim());
    out.push_str("\n[");
    out.push_str(memory.kind.trim());
    out.push(']');
    if !memory.concepts.is_empty() {
        out.push_str(" concepts: ");
        out.push_str(&memory.concepts.join(", "));
    }
    if !memory.triggers.is_empty() {
        out.push_str("\ntriggers: ");
        out.push_str(&memory.triggers.join(", "));
    }
    out.push_str("\n\n");
    out.push_str(memory.body.trim());
    truncate_chars(&out, MAX_EMBEDDING_INPUT_CHARS)
}

pub(crate) fn truncate_chars(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => text[..byte_idx].to_string(),
        None => text.to_string(),
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn build_http_client(timeout: Duration) -> Client {
    Client::builder()
        .timeout(timeout)
        .build()
        .unwrap_or_else(|_| Client::new())
}

fn normalize_and_validate_vectors(
    provider: &str,
    expected_count: usize,
    raw_vectors: Vec<Vec<f32>>,
) -> BridgeResult<Vec<Vec<f32>>> {
    if raw_vectors.len() != expected_count {
        return Err(BridgeError::Connector(format!(
            "{provider} embedding count mismatch: expected {expected_count}, got {}",
            raw_vectors.len()
        )));
    }
    let mut out = Vec::with_capacity(raw_vectors.len());
    let mut first_dims: Option<usize> = None;
    for vec in raw_vectors {
        if vec.is_empty() {
            return Err(BridgeError::Connector(format!(
                "{provider} returned an empty embedding vector"
            )));
        }
        if !vec.iter().all(|v| v.is_finite()) {
            return Err(BridgeError::Connector(format!(
                "{provider} returned a non-finite embedding component"
            )));
        }
        if let Some(expected) = first_dims
            && vec.len() != expected
        {
            return Err(BridgeError::Connector(format!(
                "{provider} returned inconsistent embedding dimensions ({expected} vs {})",
                vec.len()
            )));
        }
        first_dims.get_or_insert(vec.len());
        out.push(l2_normalize(&vec));
    }
    Ok(out)
}

fn normalize_ollama_model_tag(name: &str) -> String {
    let trimmed = name.trim().to_ascii_lowercase();
    trimmed
        .strip_suffix(":latest")
        .unwrap_or(&trimmed)
        .to_string()
}

#[derive(Debug, Clone)]
struct CachedHealth {
    checked_at: Instant,
    health: EmbeddingHealth,
}

fn read_cached_health(cache: &Mutex<Option<CachedHealth>>) -> Option<EmbeddingHealth> {
    let guard = cache.lock().ok()?;
    let entry = guard.as_ref()?;
    (entry.checked_at.elapsed() <= HEALTH_CACHE_TTL).then(|| entry.health.clone())
}

fn write_cached_health(cache: &Mutex<Option<CachedHealth>>, health: &EmbeddingHealth) {
    if let Ok(mut guard) = cache.lock() {
        *guard = Some(CachedHealth {
            checked_at: Instant::now(),
            health: health.clone(),
        });
    }
}

/// Local `Ollama` embedding provider (`POST /api/embed`, `GET /api/tags`).
pub struct OllamaEmbeddingProvider {
    client: Client,
    base_url: String,
    model: String,
    dimensions: usize,
    timeout: Duration,
    health_cache: Mutex<Option<CachedHealth>>,
}

impl std::fmt::Debug for OllamaEmbeddingProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OllamaEmbeddingProvider")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("dimensions", &self.dimensions)
            .finish_non_exhaustive()
    }
}

#[derive(Serialize)]
struct OllamaEmbedRequest<'a> {
    model: &'a str,
    input: &'a [String],
}

#[derive(Deserialize)]
struct OllamaEmbedResponse {
    #[serde(default)]
    embeddings: Vec<Vec<f32>>,
}

#[derive(Deserialize)]
struct OllamaTagsResponse {
    #[serde(default)]
    models: Vec<OllamaTagEntry>,
}

#[derive(Deserialize)]
struct OllamaTagEntry {
    #[serde(default)]
    name: String,
    #[serde(default)]
    model: String,
}

impl OllamaEmbeddingProvider {
    /// Creates an [`OllamaEmbeddingProvider`] from an [`EmbeddingConfig`].
    #[must_use]
    pub fn from_config(config: &EmbeddingConfig) -> Self {
        let base_url = if config.base_url.trim().is_empty() {
            DEFAULT_OLLAMA_BASE_URL.to_string()
        } else {
            config.base_url.trim().trim_end_matches('/').to_string()
        };
        let model = if config.model.trim().is_empty() {
            DEFAULT_OLLAMA_MODEL.to_string()
        } else {
            config.model.trim().to_string()
        };
        let timeout = config.effective_timeout();
        Self {
            client: build_http_client(timeout),
            base_url,
            model,
            dimensions: config.dimensions,
            timeout,
            health_cache: Mutex::new(None),
        }
    }

    /// Clears the short-TTL cached health probe result.
    pub fn invalidate_health_cache(&self) {
        if let Ok(mut guard) = self.health_cache.lock() {
            *guard = None;
        }
    }

    fn tag_matches_model(&self, tags: &OllamaTagsResponse) -> bool {
        let wanted_exact = self.model.trim().to_ascii_lowercase();
        let wanted_base = normalize_ollama_model_tag(&self.model);
        tags.models.iter().any(|entry| {
            [entry.name.as_str(), entry.model.as_str()]
                .into_iter()
                .filter(|s| !s.trim().is_empty())
                .any(|candidate| {
                    candidate.trim().eq_ignore_ascii_case(&wanted_exact)
                        || normalize_ollama_model_tag(candidate) == wanted_base
                })
        })
    }
}

#[async_trait]
impl EmbeddingProvider for OllamaEmbeddingProvider {
    fn name(&self) -> &'static str {
        "ollama"
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn dimensions(&self) -> usize {
        self.dimensions
    }

    async fn embed_batch(&self, texts: &[String]) -> BridgeResult<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let url = format!("{}/api/embed", self.base_url);
        let response = self
            .client
            .post(&url)
            .timeout(self.timeout)
            .json(&OllamaEmbedRequest {
                model: &self.model,
                input: texts,
            })
            .send()
            .await
            .map_err(|err| {
                let h = EmbeddingHealth::unavailable(
                    "ollama",
                    &self.model,
                    self.dimensions,
                    format!("ollama unreachable: {err}"),
                );
                write_cached_health(&self.health_cache, &h);
                BridgeError::Connector(format!("ollama embed request failed: {err}"))
            })?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            let reason = format!(
                "ollama embed HTTP {status}: {}",
                truncate_chars(body.trim(), 240)
            );
            let h = EmbeddingHealth::unavailable("ollama", &self.model, self.dimensions, &reason);
            write_cached_health(&self.health_cache, &h);
            return Err(BridgeError::Connector(reason));
        }

        let parsed: OllamaEmbedResponse = response
            .json()
            .await
            .map_err(|err| BridgeError::Connector(format!("invalid ollama embed JSON: {err}")))?;
        let normalized = normalize_and_validate_vectors("ollama", texts.len(), parsed.embeddings)?;
        let dims = normalized.first().map_or(self.dimensions, Vec::len);
        write_cached_health(
            &self.health_cache,
            &EmbeddingHealth::ok("ollama", &self.model, dims),
        );
        Ok(normalized)
    }

    async fn health_check(&self) -> EmbeddingHealth {
        if let Some(cached) = read_cached_health(&self.health_cache) {
            return cached;
        }
        let url = format!("{}/api/tags", self.base_url);
        let probe_timeout = self.timeout.min(MAX_HEALTH_TIMEOUT);
        let health = match self.client.get(&url).timeout(probe_timeout).send().await {
            Ok(resp) if resp.status().is_success() => match resp.json::<OllamaTagsResponse>().await
            {
                Ok(tags) if self.tag_matches_model(&tags) => {
                    EmbeddingHealth::ok("ollama", &self.model, self.dimensions)
                }
                Ok(_) => EmbeddingHealth::unavailable(
                    "ollama",
                    &self.model,
                    self.dimensions,
                    format!(
                        "ollama model '{}' is not installed (run `ollama pull {}`)",
                        self.model, self.model
                    ),
                ),
                Err(err) => EmbeddingHealth::unavailable(
                    "ollama",
                    &self.model,
                    self.dimensions,
                    format!("invalid ollama /api/tags response: {err}"),
                ),
            },
            Ok(resp) => EmbeddingHealth::unavailable(
                "ollama",
                &self.model,
                self.dimensions,
                format!("ollama /api/tags returned HTTP {}", resp.status()),
            ),
            Err(err) => EmbeddingHealth::unavailable(
                "ollama",
                &self.model,
                self.dimensions,
                format!("ollama unreachable: {err}"),
            ),
        };
        write_cached_health(&self.health_cache, &health);
        health
    }
}

/// `OpenAI`-compatible `/v1/embeddings` provider (`llama.cpp`, `vLLM`, `MLX`, or `OpenAI`).
pub struct OpenAiCompatEmbeddingProvider {
    client: Client,
    provider_name: String,
    base_url: String,
    model: String,
    dimensions: usize,
    timeout: Duration,
    api_key_env: Option<String>,
    health_cache: Mutex<Option<CachedHealth>>,
}

impl std::fmt::Debug for OpenAiCompatEmbeddingProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiCompatEmbeddingProvider")
            .field("provider_name", &self.provider_name)
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("dimensions", &self.dimensions)
            .field("api_key_env", &self.api_key_env)
            .finish_non_exhaustive()
    }
}

#[derive(Serialize)]
struct OpenAiEmbedRequest<'a> {
    model: &'a str,
    input: &'a [String],
}

#[derive(Deserialize)]
struct OpenAiEmbedResponse {
    #[serde(default)]
    data: Vec<OpenAiEmbedDatum>,
}

#[derive(Deserialize)]
struct OpenAiEmbedDatum {
    #[serde(default)]
    index: usize,
    #[serde(default)]
    embedding: Vec<f32>,
}

impl OpenAiCompatEmbeddingProvider {
    /// Creates an [`OpenAiCompatEmbeddingProvider`] from an [`EmbeddingConfig`].
    #[must_use]
    pub fn from_config(config: &EmbeddingConfig) -> Self {
        let provider_name = config.provider.trim().to_ascii_lowercase();
        let base_url = if config.base_url.trim().is_empty() {
            if provider_name == "openai" {
                DEFAULT_OPENAI_BASE_URL.to_string()
            } else {
                DEFAULT_OLLAMA_BASE_URL.to_string()
            }
        } else {
            config.base_url.trim().trim_end_matches('/').to_string()
        };
        let timeout = config.effective_timeout();
        Self {
            client: build_http_client(timeout),
            provider_name,
            base_url,
            model: config.model.trim().to_string(),
            dimensions: config.dimensions,
            timeout,
            api_key_env: config
                .api_key_env
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            health_cache: Mutex::new(None),
        }
    }

    fn resolve_api_key(&self) -> BridgeResult<Option<String>> {
        let Some(ref env_name) = self.api_key_env else {
            return Ok(None);
        };
        non_empty_env(env_name).map(Some).ok_or_else(|| {
            BridgeError::Connector(format!(
                "embedding API key environment variable '{env_name}' is not set"
            ))
        })
    }
}

#[async_trait]
impl EmbeddingProvider for OpenAiCompatEmbeddingProvider {
    fn name(&self) -> &str {
        &self.provider_name
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn dimensions(&self) -> usize {
        self.dimensions
    }

    async fn embed_batch(&self, texts: &[String]) -> BridgeResult<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let api_key = self.resolve_api_key()?;
        let url = format!("{}/v1/embeddings", self.base_url);
        let mut req = self
            .client
            .post(&url)
            .timeout(self.timeout)
            .json(&OpenAiEmbedRequest {
                model: &self.model,
                input: texts,
            });
        if let Some(token) = api_key {
            req = req.bearer_auth(token);
        }
        let response = req.send().await.map_err(|err| {
            BridgeError::Connector(format!(
                "{} embeddings request failed: {err}",
                self.provider_name
            ))
        })?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(BridgeError::Connector(format!(
                "{} embeddings HTTP {status}: {}",
                self.provider_name,
                truncate_chars(body.trim(), 240)
            )));
        }
        let mut parsed: OpenAiEmbedResponse = response.json().await.map_err(|err| {
            BridgeError::Connector(format!(
                "invalid {} embeddings JSON: {err}",
                self.provider_name
            ))
        })?;
        parsed.data.sort_by_key(|d| d.index);
        let raw: Vec<Vec<f32>> = parsed.data.into_iter().map(|d| d.embedding).collect();
        let normalized = normalize_and_validate_vectors(&self.provider_name, texts.len(), raw)?;
        let dims = normalized.first().map_or(self.dimensions, Vec::len);
        write_cached_health(
            &self.health_cache,
            &EmbeddingHealth::ok(&self.provider_name, &self.model, dims),
        );
        Ok(normalized)
    }

    async fn health_check(&self) -> EmbeddingHealth {
        if let Some(cached) = read_cached_health(&self.health_cache) {
            return cached;
        }
        let api_key = match self.resolve_api_key() {
            Ok(key) => key,
            Err(err) => {
                let h = EmbeddingHealth::unavailable(
                    &self.provider_name,
                    &self.model,
                    self.dimensions,
                    err.to_string(),
                );
                write_cached_health(&self.health_cache, &h);
                return h;
            }
        };
        let url = format!("{}/v1/models", self.base_url);
        let mut req = self
            .client
            .get(&url)
            .timeout(self.timeout.min(MAX_HEALTH_TIMEOUT));
        if let Some(token) = api_key {
            req = req.bearer_auth(token);
        }
        let health = match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                EmbeddingHealth::ok(&self.provider_name, &self.model, self.dimensions)
            }
            Ok(resp) => EmbeddingHealth::unavailable(
                &self.provider_name,
                &self.model,
                self.dimensions,
                format!(
                    "{} /v1/models returned HTTP {}",
                    self.provider_name,
                    resp.status()
                ),
            ),
            Err(err) => EmbeddingHealth::unavailable(
                &self.provider_name,
                &self.model,
                self.dimensions,
                format!("{} unreachable: {err}", self.provider_name),
            ),
        };
        write_cached_health(&self.health_cache, &health);
        health
    }
}

/// Google Gemini `batchEmbedContents` provider using an env-var API key (`x-goog-api-key`).
pub struct GeminiEmbeddingProvider {
    client: Client,
    base_url: String,
    model: String,
    dimensions: usize,
    timeout: Duration,
    api_key_env: String,
    health_cache: Mutex<Option<CachedHealth>>,
}

impl std::fmt::Debug for GeminiEmbeddingProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeminiEmbeddingProvider")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("dimensions", &self.dimensions)
            .field("api_key_env", &self.api_key_env)
            .finish_non_exhaustive()
    }
}

#[derive(Serialize)]
struct GeminiBatchEmbedRequest<'a> {
    requests: Vec<GeminiEmbedContentRequest<'a>>,
}

#[derive(Serialize)]
struct GeminiEmbedContentRequest<'a> {
    model: String,
    content: GeminiContent<'a>,
}

#[derive(Serialize)]
struct GeminiContent<'a> {
    parts: [GeminiPart<'a>; 1],
}

#[derive(Serialize)]
struct GeminiPart<'a> {
    text: &'a str,
}

#[derive(Deserialize)]
struct GeminiBatchEmbedResponse {
    #[serde(default)]
    embeddings: Vec<GeminiContentEmbedding>,
}

#[derive(Deserialize)]
struct GeminiContentEmbedding {
    #[serde(default)]
    values: Vec<f32>,
}

impl GeminiEmbeddingProvider {
    /// Creates a [`GeminiEmbeddingProvider`] from an [`EmbeddingConfig`].
    #[must_use]
    pub fn from_config(config: &EmbeddingConfig) -> Self {
        let base_url = if config.base_url.trim().is_empty()
            || config.base_url.trim_end_matches('/') == DEFAULT_OLLAMA_BASE_URL
        {
            DEFAULT_GEMINI_BASE_URL.to_string()
        } else {
            config.base_url.trim().trim_end_matches('/').to_string()
        };
        let model = if config.model.trim().is_empty() {
            "gemini-embedding-001".to_string()
        } else {
            config.model.trim().to_string()
        };
        let api_key_env = config
            .api_key_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_GEMINI_API_KEY_ENV)
            .to_string();
        let timeout = config.effective_timeout();
        Self {
            client: build_http_client(timeout),
            base_url,
            model,
            dimensions: config.dimensions,
            timeout,
            api_key_env,
            health_cache: Mutex::new(None),
        }
    }

    fn bare_model_id(&self) -> &str {
        self.model
            .trim()
            .strip_prefix("models/")
            .unwrap_or_else(|| self.model.trim())
    }

    fn resolve_api_key(&self) -> BridgeResult<String> {
        non_empty_env(&self.api_key_env).ok_or_else(|| {
            BridgeError::Connector(format!(
                "gemini API key environment variable '{}' is not set",
                self.api_key_env
            ))
        })
    }
}

#[async_trait]
impl EmbeddingProvider for GeminiEmbeddingProvider {
    fn name(&self) -> &'static str {
        "gemini"
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn dimensions(&self) -> usize {
        self.dimensions
    }

    async fn embed_batch(&self, texts: &[String]) -> BridgeResult<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let api_key = self.resolve_api_key()?;
        let model_id = self.bare_model_id();
        let model_resource = format!("models/{model_id}");
        let url = format!(
            "{}/v1beta/models/{model_id}:batchEmbedContents",
            self.base_url
        );
        let payload = GeminiBatchEmbedRequest {
            requests: texts
                .iter()
                .map(|text| GeminiEmbedContentRequest {
                    model: model_resource.clone(),
                    content: GeminiContent {
                        parts: [GeminiPart { text }],
                    },
                })
                .collect(),
        };

        let response = self
            .client
            .post(&url)
            .timeout(self.timeout)
            .header("x-goog-api-key", api_key)
            .json(&payload)
            .send()
            .await
            .map_err(|err| {
                BridgeError::Connector(format!("gemini batchEmbedContents request failed: {err}"))
            })?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(BridgeError::Connector(format!(
                "gemini batchEmbedContents HTTP {status}: {}",
                truncate_chars(body.trim(), 240)
            )));
        }
        let parsed: GeminiBatchEmbedResponse = response.json().await.map_err(|err| {
            BridgeError::Connector(format!("invalid gemini batchEmbedContents JSON: {err}"))
        })?;
        let raw: Vec<Vec<f32>> = parsed.embeddings.into_iter().map(|e| e.values).collect();
        let normalized = normalize_and_validate_vectors("gemini", texts.len(), raw)?;
        let dims = normalized.first().map_or(self.dimensions, Vec::len);
        write_cached_health(
            &self.health_cache,
            &EmbeddingHealth::ok("gemini", &self.model, dims),
        );
        Ok(normalized)
    }

    async fn health_check(&self) -> EmbeddingHealth {
        if let Some(cached) = read_cached_health(&self.health_cache) {
            return cached;
        }
        let api_key = match self.resolve_api_key() {
            Ok(key) => key,
            Err(err) => {
                let h = EmbeddingHealth::unavailable(
                    "gemini",
                    &self.model,
                    self.dimensions,
                    err.to_string(),
                );
                write_cached_health(&self.health_cache, &h);
                return h;
            }
        };
        let url = format!("{}/v1beta/models/{}", self.base_url, self.bare_model_id());
        let health = match self
            .client
            .get(&url)
            .timeout(self.timeout.min(MAX_HEALTH_TIMEOUT))
            .header("x-goog-api-key", api_key)
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                EmbeddingHealth::ok("gemini", &self.model, self.dimensions)
            }
            Ok(resp) => EmbeddingHealth::unavailable(
                "gemini",
                &self.model,
                self.dimensions,
                format!("gemini model check HTTP {}", resp.status()),
            ),
            Err(err) => EmbeddingHealth::unavailable(
                "gemini",
                &self.model,
                self.dimensions,
                format!("gemini unreachable: {err}"),
            ),
        };
        write_cached_health(&self.health_cache, &health);
        health
    }
}

/// Built-in zero-dependency lexical fallback provider (`provider = "none"` / `"lexical"`).
///
/// Signals lexical-only retrieval so hybrid recall falls back cleanly to `FTS5` `BM25` + triggers
/// without failing turns.
#[derive(Debug, Default, Clone, Copy)]
pub struct LexicalFallbackProvider;

#[async_trait]
impl EmbeddingProvider for LexicalFallbackProvider {
    fn name(&self) -> &'static str {
        "none"
    }

    fn model(&self) -> &'static str {
        ""
    }

    fn dimensions(&self) -> usize {
        0
    }

    fn is_lexical_only(&self) -> bool {
        true
    }

    async fn embed_batch(&self, texts: &[String]) -> BridgeResult<Vec<Vec<f32>>> {
        Ok(vec![Vec::new(); texts.len()])
    }

    async fn health_check(&self) -> EmbeddingHealth {
        EmbeddingHealth::unavailable("none", "", 0, "lexical-only fallback configured")
    }
}

/// Registry resolving the active [`EmbeddingProvider`] for a project's settings or Hub default.
pub struct EmbeddingProviderRegistry {
    default_config: EmbeddingConfig,
    default_provider: Arc<dyn EmbeddingProvider>,
    overrides: RwLock<HashMap<(String, String), Arc<dyn EmbeddingProvider>>>,
}

impl std::fmt::Debug for EmbeddingProviderRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmbeddingProviderRegistry")
            .field("default_config", &self.default_config)
            .field("default_provider", &self.default_provider.name())
            .finish_non_exhaustive()
    }
}

impl EmbeddingProviderRegistry {
    /// Builds a registry from `default_config`, instantiating the matching concrete provider.
    #[must_use]
    pub fn from_config(default_config: EmbeddingConfig) -> Self {
        let default_provider = Self::build_provider(&default_config);
        Self {
            default_config,
            default_provider,
            overrides: RwLock::new(HashMap::new()),
        }
    }

    /// Builds a registry using an explicit `default_provider` (useful for tests & benchmarks).
    #[must_use]
    pub fn with_default_provider(
        default_config: EmbeddingConfig,
        default_provider: Arc<dyn EmbeddingProvider>,
    ) -> Self {
        Self {
            default_config,
            default_provider,
            overrides: RwLock::new(HashMap::new()),
        }
    }

    /// Instantiates a concrete [`EmbeddingProvider`] from `config`.
    ///
    /// Unknown provider names log a warning and degrade gracefully to [`LexicalFallbackProvider`].
    #[must_use]
    pub fn build_provider(config: &EmbeddingConfig) -> Arc<dyn EmbeddingProvider> {
        let provider = config.provider.trim().to_ascii_lowercase();
        match provider.as_str() {
            "ollama" => Arc::new(OllamaEmbeddingProvider::from_config(config)),
            "openai" | "openai_compat" | "openai-compat" | "local_http" | "local-http" | "mlx"
            | "vllm" | "llama_cpp" | "llama-cpp" => {
                Arc::new(OpenAiCompatEmbeddingProvider::from_config(config))
            }
            "gemini" => Arc::new(GeminiEmbeddingProvider::from_config(config)),
            "none" | "lexical" | "disabled" | "off" | "" => Arc::new(LexicalFallbackProvider),
            other => {
                warn!(
                    provider = %other,
                    "unknown memory embedding provider; falling back to lexical-only mode"
                );
                Arc::new(LexicalFallbackProvider)
            }
        }
    }

    /// Returns the Hub's default [`EmbeddingConfig`].
    #[must_use]
    pub fn default_config(&self) -> &EmbeddingConfig {
        &self.default_config
    }

    /// Returns the Hub's default [`EmbeddingProvider`].
    #[must_use]
    pub fn default_provider(&self) -> Arc<dyn EmbeddingProvider> {
        Arc::clone(&self.default_provider)
    }

    /// Resolves the active [`EmbeddingProvider`] for `settings`, caching per-project overrides.
    #[must_use]
    pub fn resolve_for_settings(
        &self,
        settings: &ProjectMemorySettings,
    ) -> Arc<dyn EmbeddingProvider> {
        let provider_ov = settings
            .embedding_provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let model_ov = settings
            .embedding_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let same_provider =
            provider_ov.is_none_or(|p| p.eq_ignore_ascii_case(self.default_provider.name()));
        let same_model =
            model_ov.is_none_or(|m| m.eq_ignore_ascii_case(self.default_provider.model()));
        if same_provider && same_model {
            return Arc::clone(&self.default_provider);
        }

        let effective_cfg = self
            .default_config
            .with_project_overrides(provider_ov, model_ov);
        let cache_key = (
            effective_cfg.provider.trim().to_ascii_lowercase(),
            effective_cfg.model.trim().to_string(),
        );
        if let Ok(guard) = self.overrides.read()
            && let Some(existing) = guard.get(&cache_key)
        {
            return Arc::clone(existing);
        }

        debug!(
            project = %settings.project_slug,
            provider = %cache_key.0,
            model = %cache_key.1,
            "instantiating per-project memory embedding provider override"
        );
        let built = Self::build_provider(&effective_cfg);
        if let Ok(mut guard) = self.overrides.write() {
            let entry = guard.entry(cache_key).or_insert_with(|| Arc::clone(&built));
            return Arc::clone(entry);
        }
        built
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_project_overrides_applies_provider_model_and_dimension_defaults() {
        let base = EmbeddingConfig::default();
        assert_eq!(base.provider, "ollama");
        assert_eq!(base.model, DEFAULT_OLLAMA_MODEL);
        assert_eq!(base.dimensions, DEFAULT_EMBEDDING_DIMENSIONS);

        let openai = base.with_project_overrides(Some("openai"), None);
        assert_eq!(openai.provider, "openai");
        assert_eq!(openai.base_url, DEFAULT_OPENAI_BASE_URL);
        assert_eq!(
            openai.api_key_env.as_deref(),
            Some(DEFAULT_OPENAI_API_KEY_ENV)
        );
        assert_eq!(openai.model, DEFAULT_OPENAI_MODEL);
        assert_eq!(openai.dimensions, DEFAULT_OPENAI_DIMENSIONS);

        // Blank whitespace-only model override is treated identically to `None`.
        let gemini = base.with_project_overrides(Some("gemini"), Some("   "));
        assert_eq!(gemini.provider, "gemini");
        assert_eq!(gemini.base_url, DEFAULT_GEMINI_BASE_URL);
        assert_eq!(
            gemini.api_key_env.as_deref(),
            Some(DEFAULT_GEMINI_API_KEY_ENV)
        );
        assert_eq!(gemini.model, DEFAULT_GEMINI_MODEL);
        assert_eq!(gemini.dimensions, DEFAULT_GEMINI_DIMENSIONS);

        let none = base.with_project_overrides(Some("none"), None);
        assert_eq!(none.provider, "none");
        assert_eq!(none.model, "");
        assert_eq!(none.dimensions, 0);

        let lexical = base.with_project_overrides(Some("lexical"), None);
        assert_eq!(lexical.provider, "lexical");
        assert_eq!(lexical.model, "");
        assert_eq!(lexical.dimensions, 0);

        // Switching back from OpenAI/lexical to Ollama restores Ollama defaults.
        let back_to_ollama = openai.with_project_overrides(Some("ollama"), None);
        assert_eq!(back_to_ollama.provider, "ollama");
        assert_eq!(back_to_ollama.base_url, DEFAULT_OLLAMA_BASE_URL);
        assert_eq!(back_to_ollama.api_key_env, None);
        assert_eq!(back_to_ollama.model, DEFAULT_OLLAMA_MODEL);
        assert_eq!(back_to_ollama.dimensions, DEFAULT_EMBEDDING_DIMENSIONS);

        // Explicit model override always wins.
        let custom_openai =
            base.with_project_overrides(Some("openai"), Some("text-embedding-3-large"));
        assert_eq!(custom_openai.provider, "openai");
        assert_eq!(custom_openai.model, "text-embedding-3-large");
    }
}
