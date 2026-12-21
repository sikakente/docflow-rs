//! Model server settings from environment variables.

use std::fmt;
use std::time::Duration;

use thiserror::Error;

/// Long enough for a 7B vision model to read a dense page on a modest GPU,
/// short enough that a hung server frees the workflow step.
const DEFAULT_TIMEOUT: Duration = Duration::from_mins(2);
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Room for a receipt with a few dozen line items, each with text and boxes.
const DEFAULT_MAX_TOKENS: u32 = 4096;

#[derive(Debug, Error, PartialEq, Eq)]
#[error("{key}: {reason}")]
pub struct ConfigError {
    pub key: &'static str,
    pub reason: String,
}

#[derive(Clone, PartialEq)]
pub struct VlmConfig {
    /// The OpenAI-compatible API root, including `/v1`, without a trailing slash.
    pub base_url: String,
    /// The served model name, as passed to `vllm serve` (or `--served-model-name`).
    pub model: String,
    /// Bearer token, if the server wants one (`vllm serve --api-key`). Redacted
    /// from `Debug`.
    pub api_key: Option<String>,
    /// The whole request, including reading the response.
    pub timeout: Duration,
    pub connect_timeout: Duration,
    pub max_tokens: u32,
}

impl VlmConfig {
    /// A config with defaults for everything but the server and model.
    #[must_use]
    pub fn new(base_url: &str, model: &str) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_owned(),
            model: model.to_owned(),
            api_key: None,
            timeout: DEFAULT_TIMEOUT,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            max_tokens: DEFAULT_MAX_TOKENS,
        }
    }

    /// Reads `VLM_BASE_URL`, `VLM_MODEL`, `VLM_API_KEY`, `VLM_TIMEOUT_SECS`,
    /// `VLM_CONNECT_TIMEOUT_SECS` and `VLM_MAX_TOKENS`.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Reads settings through `lookup`, so tests don't touch the process environment.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let lookup = |key: &str| lookup(key).filter(|value| !value.trim().is_empty());
        let required = |key: &'static str| {
            lookup(key).ok_or_else(|| ConfigError {
                key,
                reason: "must be set".into(),
            })
        };
        let number = |key: &'static str| -> Result<Option<u64>, ConfigError> {
            lookup(key)
                .map(|value| value.trim().parse())
                .transpose()
                .map_err(|_| ConfigError {
                    key,
                    reason: "must be a whole number".into(),
                })
        };

        let base_url = required("VLM_BASE_URL")?;
        if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
            return Err(ConfigError {
                key: "VLM_BASE_URL",
                reason: format!(
                    "must be an http(s) URL such as http://localhost:8000/v1, got `{base_url}`"
                ),
            });
        }
        let mut config = Self::new(&base_url, &required("VLM_MODEL")?);
        config.api_key = lookup("VLM_API_KEY");
        if let Some(secs) = number("VLM_TIMEOUT_SECS")? {
            config.timeout = Duration::from_secs(secs);
        }
        if let Some(secs) = number("VLM_CONNECT_TIMEOUT_SECS")? {
            config.connect_timeout = Duration::from_secs(secs);
        }
        if let Some(tokens) = number("VLM_MAX_TOKENS")? {
            config.max_tokens = u32::try_from(tokens).map_err(|_| ConfigError {
                key: "VLM_MAX_TOKENS",
                reason: "is too large".into(),
            })?;
        }
        Ok(config)
    }
}

impl fmt::Debug for VlmConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VlmConfig")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("timeout", &self.timeout)
            .field("connect_timeout", &self.connect_timeout)
            .field("max_tokens", &self.max_tokens)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn from(pairs: &[(&str, &str)]) -> Result<VlmConfig, ConfigError> {
        let env: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        VlmConfig::from_lookup(|key| env.get(key).cloned())
    }

    #[test]
    fn defaults_apply_when_only_server_and_model_are_set() {
        let config = from(&[
            ("VLM_BASE_URL", "http://localhost:8000/v1/"),
            ("VLM_MODEL", "Qwen/Qwen2.5-VL-7B-Instruct"),
        ])
        .unwrap();
        assert_eq!(config.base_url, "http://localhost:8000/v1");
        assert_eq!(config.api_key, None);
        assert_eq!(config.timeout, DEFAULT_TIMEOUT);
    }

    #[test]
    fn server_and_model_are_required() {
        let error = from(&[("VLM_MODEL", "m")]).unwrap_err();
        assert_eq!(error.key, "VLM_BASE_URL");
        let error = from(&[("VLM_BASE_URL", "localhost:8000")]).unwrap_err();
        assert!(error.reason.contains("http"), "{error}");
    }

    #[test]
    fn timeouts_and_limits_are_parsed() {
        let config = from(&[
            ("VLM_BASE_URL", "https://vlm.example/v1"),
            ("VLM_MODEL", "m"),
            ("VLM_API_KEY", "token"),
            ("VLM_TIMEOUT_SECS", "30"),
            ("VLM_MAX_TOKENS", "2048"),
        ])
        .unwrap();
        assert_eq!(config.timeout, Duration::from_secs(30));
        assert_eq!(config.max_tokens, 2048);
        let error = from(&[
            ("VLM_BASE_URL", "https://vlm.example/v1"),
            ("VLM_MODEL", "m"),
            ("VLM_TIMEOUT_SECS", "soon"),
        ])
        .unwrap_err();
        assert_eq!(error.key, "VLM_TIMEOUT_SECS");
    }

    #[test]
    fn debug_hides_the_api_key() {
        let mut config = VlmConfig::new("http://x/v1", "m");
        config.api_key = Some("token-value".into());
        assert!(!format!("{config:?}").contains("token-value"));
    }
}
