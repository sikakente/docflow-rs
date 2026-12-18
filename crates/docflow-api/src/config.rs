//! Configuration from environment variables, validated once at startup.

use std::net::SocketAddr;

use anyhow::Context;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub bind_addr: SocketAddr,
    pub log_format: LogFormat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFormat {
    /// Human-readable, for local development.
    Pretty,
    /// One JSON object per line, for log shipping.
    Json,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Reads settings through `lookup`, so tests don't touch the process environment.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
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

        Ok(Self {
            bind_addr,
            log_format,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_apply_when_nothing_is_set() {
        let config = Config::from_lookup(|_| None).unwrap();
        assert_eq!(config.bind_addr.port(), 8080);
        assert_eq!(config.log_format, LogFormat::Pretty);
    }

    #[test]
    fn invalid_values_fail_fast() {
        let bad_addr = Config::from_lookup(|key| {
            (key == "DOCFLOW_BIND_ADDR").then(|| "not-an-address".to_owned())
        });
        assert!(bad_addr.is_err());

        let bad_format =
            Config::from_lookup(|key| (key == "DOCFLOW_LOG_FORMAT").then(|| "xml".to_owned()));
        assert!(bad_format.is_err());
    }
}
