//! Why an extraction failed, and whether trying again could help.
//!
//! The workflow retries some failures and gives up on others, so every error
//! says which it is. Bad model output is an error like any other: it becomes a
//! `ProcessingFailed` event, never a panic or a half-filled result.

use std::borrow::Cow;
use std::time::Duration;

use docflow_core::DocumentKind;
use docflow_core::events::{DocumentEvent, Stage};
use thiserror::Error;

/// The longest response body kept in an error. Error pages can be large, and
/// the message ends up in the event log.
const MAX_BODY_CHARS: usize = 512;

#[derive(Debug, Error)]
pub enum ExtractError {
    /// The kind has no output schema yet. Retrying won't add one.
    #[error("{0:?} documents have no extraction schema yet")]
    UnsupportedKind(DocumentKind),

    /// The bytes aren't an image the model can read (for example a PDF, which
    /// must be rendered to page images first).
    #[error("unsupported page image: {0}")]
    UnsupportedImage(String),

    #[error("model request timed out after {0:?}")]
    Timeout(Duration),

    /// The server couldn't be reached or the connection broke. Holds the
    /// whole cause chain as text ("error sending request: connection
    /// refused"), since that is what ends up in the event log.
    #[error("model server unavailable: {0}")]
    Unavailable(String),

    /// The server answered with an error status.
    #[error("model server returned HTTP {status}: {body}")]
    Http { status: u16, body: String },

    /// The response isn't JSON, or was cut off. `raw` is the model's output,
    /// kept for logs and debugging but out of the event log.
    #[error("model output is malformed: {reason}")]
    MalformedOutput { reason: String, raw: String },

    /// The output parsed but breaks the schema or a domain rule (a confidence
    /// above 1, a box off the page, an impossible date).
    #[error("model output violates the schema: {reason}")]
    SchemaViolation { reason: String, raw: String },
}

impl ExtractError {
    pub(crate) fn http(status: u16, body: &str) -> Self {
        // Without NUL characters, which the event log can't store.
        let mut chars = body.chars().filter(|c| *c != '\0');
        let mut kept: String = chars.by_ref().take(MAX_BODY_CHARS).collect();
        if chars.next().is_some() {
            kept.push('…');
        }
        Self::Http { status, body: kept }
    }

    /// Whether the same request could succeed later.
    ///
    /// Bad model output counts as retryable: sampling, load and server
    /// versions vary between attempts. Callers cap the number of attempts.
    /// Client errors such as `401` or `400` mean the configuration or request
    /// is wrong, and retrying only repeats them.
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::UnsupportedKind(_) | Self::UnsupportedImage(_) => false,
            Self::Http { status, .. } => *status == 408 || *status == 429 || *status >= 500,
            Self::Timeout(_)
            | Self::Unavailable(_)
            | Self::MalformedOutput { .. }
            | Self::SchemaViolation { .. } => true,
        }
    }

    /// A short name for the failure, for the `error.type` span attribute. The
    /// status code for HTTP errors, as the semantic conventions ask.
    #[must_use]
    pub fn error_type(&self) -> Cow<'static, str> {
        match self {
            Self::UnsupportedKind(_) => "unsupported_kind".into(),
            Self::UnsupportedImage(_) => "unsupported_image".into(),
            Self::Timeout(_) => "timeout".into(),
            Self::Unavailable(_) => "unavailable".into(),
            Self::Http { status, .. } => status.to_string().into(),
            Self::MalformedOutput { .. } => "malformed_output".into(),
            Self::SchemaViolation { .. } => "schema_violation".into(),
        }
    }

    /// What happened, without anything that may have come from the page: a
    /// rejected value, or an error body that echoes the request. For logs and
    /// other places read by people who may not see documents. The full message
    /// (`Display`) belongs in the document's own log.
    #[must_use]
    pub fn without_content(&self) -> String {
        match self {
            Self::MalformedOutput { .. } => "model output is malformed".into(),
            Self::SchemaViolation { .. } => "model output violates the schema".into(),
            Self::Http { status, .. } => format!("model server returned HTTP {status}"),
            Self::UnsupportedKind(_)
            | Self::UnsupportedImage(_)
            | Self::Timeout(_)
            | Self::Unavailable(_) => self.to_string(),
        }
    }

    /// The model's rejected output, if there was any. Document content.
    #[must_use]
    pub fn raw_output(&self) -> Option<&str> {
        match self {
            Self::MalformedOutput { raw, .. } | Self::SchemaViolation { raw, .. } => Some(raw),
            _ => None,
        }
    }

    /// The event that records this failure in the document's log.
    #[must_use]
    pub fn to_event(&self) -> DocumentEvent {
        DocumentEvent::ProcessingFailed {
            stage: Stage::Extraction,
            reason: self.to_string(),
            retryable: self.is_retryable(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_errors_and_rate_limits_are_retryable() {
        assert!(ExtractError::http(503, "busy").is_retryable());
        assert!(ExtractError::http(429, "slow down").is_retryable());
        assert!(!ExtractError::http(401, "bad key").is_retryable());
        assert!(!ExtractError::http(400, "bad request").is_retryable());
    }

    #[test]
    fn unsupported_inputs_are_not_retryable() {
        assert!(!ExtractError::UnsupportedKind(DocumentKind::Invoice).is_retryable());
        assert!(!ExtractError::UnsupportedImage("pdf".into()).is_retryable());
    }

    #[test]
    fn long_error_bodies_are_truncated() {
        let ExtractError::Http { body, .. } = ExtractError::http(500, &"x".repeat(10_000)) else {
            unreachable!()
        };
        assert_eq!(body.chars().count(), MAX_BODY_CHARS + 1);
    }

    #[test]
    fn error_bodies_are_kept_for_the_event_log_but_not_for_logs() {
        let error = ExtractError::http(400, "bad\0 page: LANTERN STREET BAKERY");
        assert!(
            error
                .to_string()
                .ends_with("bad page: LANTERN STREET BAKERY")
        );
        assert_eq!(error.without_content(), "model server returned HTTP 400");
    }

    #[test]
    fn failures_become_extraction_events() {
        let event = ExtractError::Timeout(Duration::from_secs(30)).to_event();
        assert_eq!(
            event,
            DocumentEvent::ProcessingFailed {
                stage: Stage::Extraction,
                reason: "model request timed out after 30s".into(),
                retryable: true,
            }
        );
    }
}
