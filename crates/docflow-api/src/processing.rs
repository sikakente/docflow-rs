//! Starting the processing workflow through Restate's ingress.
//!
//! The API only enqueues: it sends the document id to
//! `DocumentProcessor/process_document/send` and returns once Restate has
//! accepted the invocation. The worker does the rest (ADR 0003).

use async_trait::async_trait;
use docflow_core::DocumentId;
use thiserror::Error;

/// Longest response body kept in an error message.
const MAX_BODY_CHARS: usize = 256;

#[derive(Debug, Error)]
#[error("could not start processing: {0}")]
pub struct StartError(pub String);

/// Starts processing for an uploaded document.
#[async_trait]
pub trait Processing: Send + Sync {
    async fn start(&self, document_id: DocumentId) -> Result<(), StartError>;
}

/// Restate's HTTP ingress.
#[derive(Debug, Clone)]
pub struct RestateIngress {
    http: reqwest::Client,
    endpoint: String,
}

impl RestateIngress {
    /// `base_url` is the ingress root, such as `http://localhost:8080`.
    pub fn new(base_url: &str) -> Result<Self, StartError> {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .map_err(|error| StartError(error.to_string()))?;
        let endpoint = format!(
            "{}/DocumentProcessor/process_document/send",
            base_url.trim_end_matches('/')
        );
        Ok(Self { http, endpoint })
    }
}

#[async_trait]
impl Processing for RestateIngress {
    #[tracing::instrument(name = "start processing", skip_all, fields(otel.kind = "producer"))]
    async fn start(&self, document_id: DocumentId) -> Result<(), StartError> {
        let mut request = self.http.post(&self.endpoint);
        // Restate keeps these with the invocation and hands them to the
        // worker, whose spans then join this trace.
        for (name, value) in docflow_telemetry::trace_headers() {
            request = request.header(name, value);
        }
        // The document id doubles as the idempotency key: a retried start
        // attaches to the invocation already running instead of adding one.
        let response = request
            .header("idempotency-key", document_id.to_string())
            .json(&document_id.to_string())
            .send()
            .await
            .map_err(|error| StartError(error.without_url().to_string()))?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        let body = response.text().await.unwrap_or_default();
        let body: String = body.chars().take(MAX_BODY_CHARS).collect();
        Err(StartError(format!(
            "Restate ingress returned {status}: {body}"
        )))
    }
}
