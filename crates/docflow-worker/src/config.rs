//! Worker settings from environment variables, validated once at startup.
//!
//! The model server settings (`VLM_*`) are read by
//! [`docflow_extract::VlmConfig`]. The storage settings are the API's.

use std::fmt;
use std::net::SocketAddr;
use std::str::FromStr;
use std::time::Duration;

use anyhow::Context;
use docflow_core::{Confidence, ReconcileConfig};

use crate::process::RetryPolicy;

#[derive(Clone, PartialEq)]
pub struct WorkerConfig {
    /// Where Restate reaches the service. 9080 is Restate's convention.
    pub bind_addr: SocketAddr,
    /// Contains a password, so `Debug` redacts it.
    pub database_url: String,
    pub s3_endpoint: Option<String>,
    pub s3_bucket: String,
    pub reconcile: ReconcileConfig,
    pub retry: RetryPolicy,
    /// `DOCFLOW_LOG_DOCUMENT_CONTENT`. Off unless asked for.
    pub log_content: bool,
}

impl WorkerConfig {
    pub fn from_env() -> anyhow::Result<Self> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Reads settings through `lookup`, so tests don't touch the process environment.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let lookup = |key: &str| lookup(key).filter(|value| !value.trim().is_empty());
        let required = |key: &str| lookup(key).with_context(|| format!("{key} must be set"));

        // The same variable and default as the API, so both agree on which
        // fields need review.
        let auto_approve: f32 = setting(&lookup, "DOCFLOW_AUTO_APPROVE_CONFIDENCE", "0.9")?;
        let auto_approve = Confidence::new(auto_approve)
            .context("DOCFLOW_AUTO_APPROVE_CONFIDENCE must be within 0.0..=1.0")?;
        let mut reconcile = ReconcileConfig::new(auto_approve);
        reconcile.total_tolerance_minor = setting(&lookup, "DOCFLOW_TOTAL_TOLERANCE_MINOR", "2")?;

        let max_attempts: u32 = setting(&lookup, "DOCFLOW_MAX_ATTEMPTS", "3")?;
        anyhow::ensure!(max_attempts >= 1, "DOCFLOW_MAX_ATTEMPTS must be at least 1");
        let retry = RetryPolicy {
            max_attempts,
            initial_backoff: Duration::from_secs(setting(
                &lookup,
                "DOCFLOW_RETRY_BACKOFF_SECS",
                "5",
            )?),
            ..RetryPolicy::default()
        };

        Ok(Self {
            bind_addr: setting(&lookup, "DOCFLOW_WORKER_BIND_ADDR", "0.0.0.0:9080")?,
            database_url: required("DATABASE_URL")?,
            s3_endpoint: lookup("S3_ENDPOINT"),
            s3_bucket: required("S3_BUCKET")?,
            reconcile,
            retry,
            log_content: setting(&lookup, "DOCFLOW_LOG_DOCUMENT_CONTENT", "false")?,
        })
    }
}

/// Parses `key`, or `default` when it is unset.
fn setting<T: FromStr>(
    lookup: &impl Fn(&str) -> Option<String>,
    key: &str,
    default: &str,
) -> anyhow::Result<T> {
    let value = lookup(key).unwrap_or_else(|| default.to_owned());
    value
        .trim()
        .parse()
        .map_err(|_| anyhow::anyhow!("{key} has an invalid value `{value}`"))
}

impl fmt::Debug for WorkerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkerConfig")
            .field("bind_addr", &self.bind_addr)
            .field("database_url", &"<redacted>")
            .field("s3_endpoint", &self.s3_endpoint)
            .field("s3_bucket", &self.s3_bucket)
            .field("reconcile", &self.reconcile)
            .field("retry", &self.retry)
            .field("log_content", &self.log_content)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(extra: &[(&str, &str)]) -> anyhow::Result<WorkerConfig> {
        let extra: Vec<(String, String)> = extra
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        WorkerConfig::from_lookup(|key| {
            extra
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
                .or_else(|| match key {
                    "DATABASE_URL" => Some("postgres://docflow:secret@localhost/docflow".into()),
                    "S3_BUCKET" => Some("docflow-documents".into()),
                    _ => None,
                })
        })
    }

    #[test]
    fn defaults_apply_when_only_storage_is_set() {
        let config = with(&[]).unwrap();
        assert_eq!(config.bind_addr.port(), 9080);
        assert_eq!(config.retry.max_attempts, 3);
        assert_eq!(config.reconcile.total_tolerance_minor, 2);
        assert!(!format!("{config:?}").contains("secret"));
        assert!(!config.log_content);
    }

    #[test]
    fn invalid_values_fail_fast() {
        for (key, value) in [
            ("DOCFLOW_MAX_ATTEMPTS", "0"),
            ("DOCFLOW_MAX_ATTEMPTS", "many"),
            ("DOCFLOW_AUTO_APPROVE_CONFIDENCE", "2"),
            ("DOCFLOW_WORKER_BIND_ADDR", "nowhere"),
            ("DOCFLOW_LOG_DOCUMENT_CONTENT", "maybe"),
        ] {
            assert!(
                with(&[(key, value)]).is_err(),
                "{key}={value} should be rejected"
            );
        }
    }
}
