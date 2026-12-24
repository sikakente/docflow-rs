//! Configuration from environment variables, validated once at startup.

use std::fmt;
use std::net::SocketAddr;

use anyhow::Context;
use chrono::TimeDelta;
use docflow_core::Confidence;
use docflow_telemetry::LogFormat;

/// Uploads above this are rejected unless `DOCFLOW_MAX_UPLOAD_BYTES` says
/// otherwise. Large enough for a multi-page scanned PDF, small enough that a
/// request held in memory can't exhaust the pod.
const DEFAULT_MAX_UPLOAD_BYTES: usize = 20 * 1024 * 1024;

/// Fields at or above this confidence need no human review. A
/// starting point, not a measured one: `docflow-eval` shows which threshold a
/// given model's results support, and it differs between models.
const DEFAULT_AUTO_APPROVE: f32 = 0.9;

/// A healthy run writes an event at least every few minutes: a model call is
/// cut off after two by default, and so is the longest wait between attempts.
const DEFAULT_STUCK_AFTER_SECS: u32 = 15 * 60;

/// Below this, a document whose model call is merely slow would look stuck.
const MIN_STUCK_AFTER_SECS: u32 = 60;

#[derive(Clone, PartialEq)]
pub struct Config {
    pub bind_addr: SocketAddr,
    pub log_format: LogFormat,
    /// Contains a password, so `Debug` redacts it.
    pub database_url: String,
    /// Set for MinIO or another S3-compatible store; unset means AWS S3.
    pub s3_endpoint: Option<String>,
    pub s3_bucket: String,
    pub max_upload_bytes: usize,
    pub auto_approve: Confidence,
    pub stuck_after: TimeDelta,
    /// Restate's ingress, where processing is started.
    pub restate_ingress_url: String,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Reads settings through `lookup`, so tests don't touch the process environment.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let lookup = |key: &str| lookup(key).filter(|value| !value.is_empty());
        let required = |key: &str| lookup(key).with_context(|| format!("{key} must be set"));

        let bind_addr = lookup("DOCFLOW_BIND_ADDR")
            .unwrap_or_else(|| "0.0.0.0:8080".to_owned())
            .parse()
            .context("DOCFLOW_BIND_ADDR must be a socket address such as 0.0.0.0:8080")?;

        let log_format = match lookup("DOCFLOW_LOG_FORMAT").as_deref() {
            None | Some("pretty") => LogFormat::Pretty,
            Some("json") => LogFormat::Json,
            Some(other) => {
                anyhow::bail!("DOCFLOW_LOG_FORMAT must be `pretty` or `json`, got `{other}`")
            }
        };

        let max_upload_bytes = match lookup("DOCFLOW_MAX_UPLOAD_BYTES") {
            None => DEFAULT_MAX_UPLOAD_BYTES,
            Some(value) => value
                .parse()
                .context("DOCFLOW_MAX_UPLOAD_BYTES must be a whole number of bytes")?,
        };

        let auto_approve = match lookup("DOCFLOW_AUTO_APPROVE_CONFIDENCE") {
            None => DEFAULT_AUTO_APPROVE,
            Some(value) => value
                .parse()
                .context("DOCFLOW_AUTO_APPROVE_CONFIDENCE must be a number")?,
        };
        let auto_approve = Confidence::new(auto_approve)
            .context("DOCFLOW_AUTO_APPROVE_CONFIDENCE must be within 0.0..=1.0")?;

        let stuck_after: u32 = match lookup("DOCFLOW_STUCK_AFTER_SECS") {
            None => DEFAULT_STUCK_AFTER_SECS,
            Some(value) => value
                .parse()
                .context("DOCFLOW_STUCK_AFTER_SECS must be a whole number of seconds")?,
        };
        anyhow::ensure!(
            stuck_after >= MIN_STUCK_AFTER_SECS,
            "DOCFLOW_STUCK_AFTER_SECS must be at least {MIN_STUCK_AFTER_SECS}"
        );

        Ok(Self {
            bind_addr,
            log_format,
            database_url: required("DATABASE_URL")?,
            s3_endpoint: lookup("S3_ENDPOINT"),
            s3_bucket: required("S3_BUCKET")?,
            max_upload_bytes,
            auto_approve,
            stuck_after: TimeDelta::seconds(stuck_after.into()),
            // Restate listens on 8080, the API's own default, so the local
            // stack maps it to 8081 on the host.
            restate_ingress_url: lookup("RESTATE_INGRESS_URL")
                .unwrap_or_else(|| "http://localhost:8081".to_owned()),
        })
    }
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("bind_addr", &self.bind_addr)
            .field("log_format", &self.log_format)
            .field("database_url", &"<redacted>")
            .field("s3_endpoint", &self.s3_endpoint)
            .field("s3_bucket", &self.s3_bucket)
            .field("max_upload_bytes", &self.max_upload_bytes)
            .field("auto_approve", &self.auto_approve)
            .field("stuck_after", &self.stuck_after)
            .field("restate_ingress_url", &self.restate_ingress_url)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal(key: &str) -> Option<String> {
        match key {
            "DATABASE_URL" => Some("postgres://docflow:secret@localhost/docflow".into()),
            "S3_BUCKET" => Some("docflow-documents".into()),
            _ => None,
        }
    }

    #[test]
    fn defaults_apply_when_only_required_values_are_set() {
        let config = Config::from_lookup(minimal).unwrap();
        assert_eq!(config.bind_addr.port(), 8080);
        assert_eq!(config.log_format, LogFormat::Pretty);
        assert_eq!(config.s3_endpoint, None);
        assert_eq!(config.max_upload_bytes, DEFAULT_MAX_UPLOAD_BYTES);
    }

    #[test]
    fn storage_settings_are_required() {
        let missing = Config::from_lookup(|_| None).unwrap_err();
        assert!(missing.to_string().contains("DATABASE_URL"));

        let empty_bucket = Config::from_lookup(|key| {
            if key == "S3_BUCKET" {
                Some(String::new())
            } else {
                minimal(key)
            }
        });
        assert!(empty_bucket.unwrap_err().to_string().contains("S3_BUCKET"));
    }

    #[test]
    fn invalid_values_fail_fast() {
        for (key, value) in [
            ("DOCFLOW_BIND_ADDR", "not-an-address"),
            ("DOCFLOW_LOG_FORMAT", "xml"),
            ("DOCFLOW_MAX_UPLOAD_BYTES", "lots"),
            ("DOCFLOW_AUTO_APPROVE_CONFIDENCE", "1.5"),
            ("DOCFLOW_STUCK_AFTER_SECS", "5"),
        ] {
            let result = Config::from_lookup(|k| {
                if k == key {
                    Some(value.into())
                } else {
                    minimal(k)
                }
            });
            assert!(result.is_err(), "{key}={value} should be rejected");
        }
    }

    #[test]
    fn debug_output_hides_the_database_password() {
        let config = Config::from_lookup(minimal).unwrap();
        assert!(!format!("{config:?}").contains("secret"));
    }
}
