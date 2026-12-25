//! The processing workflow: load, extract, record, reconcile, complete.
//!
//! Each step runs through the [`Journal`], so a replay reuses recorded
//! results. That matters most for extraction: asking the model again on
//! replay could return a different answer from the one already appended.
//!
//! Model and input failures are recorded as `ProcessingFailed` and retried
//! here, with durable sleeps between attempts, rather than left to Restate's
//! step retries. That way every failed attempt is visible in the document's
//! log, and the workflow knows exactly which sequence number it is at.

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use docflow_core::events::{DocumentEvent, Stage};
use docflow_core::reconcile::reconcile;
use docflow_core::{DocumentId, DocumentKind, DocumentState, ReconcileConfig, Reconciliation};
use docflow_extract::{ExtractError, Extraction, Extractor, PageImage};
use docflow_store::{BlobStore, ContentHash, EventStore};
use docflow_telemetry::record_error;
use serde::{Deserialize, Serialize};
use tracing::Span;
use tracing::field::Empty;

use crate::append::{append_once, store_error};
use crate::journal::{Journal, StepError};

/// How many times to try extraction, and how long to wait in between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Attempts in total, including the first. At least 1.
    pub max_attempts: u32,
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
}

impl RetryPolicy {
    /// The wait after failed attempt `attempt` (1-based): doubling from
    /// `initial_backoff`, capped at `max_backoff`.
    #[must_use]
    pub fn backoff(&self, attempt: u32) -> Duration {
        let factor = 2_u32.saturating_pow(attempt.saturating_sub(1));
        self.initial_backoff
            .saturating_mul(factor)
            .min(self.max_backoff)
    }
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            initial_backoff: Duration::from_secs(5),
            max_backoff: Duration::from_mins(2),
        }
    }
}

/// What the workflow needs. Shared by every invocation.
pub struct Processor {
    pub events: Arc<dyn EventStore>,
    pub blobs: Arc<dyn BlobStore>,
    pub extractor: Arc<dyn Extractor>,
    pub reconcile: ReconcileConfig,
    pub retry: RetryPolicy,
    /// Whether rejected model output may be logged. It is document content, so
    /// this is for debugging a prompt on documents that aren't private.
    pub log_content: bool,
}

/// How an invocation ended, returned to whoever called it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Summary {
    /// Extraction had already completed, so nothing was done. Calling the
    /// workflow twice for a document is harmless.
    AlreadyProcessed,
    Processed {
        kind: DocumentKind,
        /// Fields waiting for a reviewer. Empty means auto-approved.
        pending: Vec<String>,
    },
}

/// The document as the workflow found it.
#[derive(Debug, Serialize, Deserialize)]
struct Loaded {
    sha256: String,
    version: u64,
    extraction_completed: bool,
    /// Only for the latency on the trace. Optional so that invocations
    /// journaled before it existed still replay.
    #[serde(default)]
    uploaded_at: Option<DateTime<Utc>>,
}

/// A failed attempt, as recorded on `ProcessingFailed`.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Failure {
    stage: Stage,
    /// May quote the page, so it goes in the document's log and nowhere else.
    reason: String,
    /// The reason without document content, for logs and Restate. Defaulted so
    /// that failures journaled before it existed still replay.
    #[serde(default = "undescribed")]
    summary: String,
    retryable: bool,
}

fn undescribed() -> String {
    "processing failed".into()
}

impl Failure {
    fn new(error: &ExtractError, log_content: bool) -> Self {
        if log_content {
            let raw = error.raw_output().unwrap_or_default();
            tracing::warn!(%error, raw, "extraction failed (logging document content)");
        }
        Self {
            stage: Stage::Extraction,
            reason: error.to_string(),
            summary: error.without_content(),
            retryable: error.is_retryable(),
        }
    }
}

/// One extraction attempt. A journaled value either way, so a failure is
/// replayed as the same failure.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "attempt", rename_all = "snake_case")]
enum Attempt {
    Extracted { extraction: Extraction },
    Failed { failure: Failure },
}

/// The span for one run of the workflow. If Restate suspends an invocation
/// (say, during a long backoff) or retries it, each run has its own span in
/// the same trace.
pub(crate) fn span(document_id: DocumentId) -> Span {
    tracing::info_span!(
        "process_document",
        otel.kind = "consumer",
        otel.status_code = Empty,
        "error.type" = Empty,
        document.id = %document_id,
        docflow.document.kind = Empty,
        docflow.document.latency_ms = Empty,
        docflow.attempts = Empty,
        docflow.fields.pending = Empty,
    )
}

/// Records how a run settled. The latency is from upload to now: what a user
/// waits, including queueing and backoff, not just model time.
///
/// Called once per run, because the tracing bridge exports a field recorded
/// twice as two attributes instead of replacing the first.
fn record_settled(loaded: &Loaded, attempts: u32) {
    let span = Span::current();
    span.record("docflow.attempts", i64::from(attempts));
    if let Some(uploaded_at) = loaded.uploaded_at {
        let latency = (Utc::now() - uploaded_at).num_milliseconds();
        span.record("docflow.document.latency_ms", latency);
    }
}

/// Processes one uploaded document.
///
/// Returns an error after recording a terminal `ProcessingFailed`, so the
/// invocation itself fails too. Success is only returned once
/// `ExtractionCompleted` is in the log.
pub async fn process(
    journal: &impl Journal,
    processor: Arc<Processor>,
    document_id: DocumentId,
) -> Result<Summary, StepError> {
    let p = processor.clone();
    let loaded = journal
        .step("load", move || async move { load(&p, document_id).await })
        .await?;
    if loaded.extraction_completed {
        return Ok(Summary::AlreadyProcessed);
    }
    let mut sequence = loaded.version;
    let max_attempts = processor.retry.max_attempts.max(1);

    for attempt in 1..=max_attempts {
        let (p, sha256) = (processor.clone(), loaded.sha256.clone());
        let outcome = journal
            .step("extract", move || async move { extract(&p, &sha256).await })
            .await?;

        let failure = match outcome {
            Attempt::Extracted { extraction } => {
                let summary =
                    complete(journal, &processor, document_id, sequence, extraction).await?;
                record_settled(&loaded, attempt);
                return Ok(summary);
            }
            Attempt::Failed { failure } => failure,
        };

        let gave_up = !failure.retryable || attempt == max_attempts;
        let suffix = if failure.retryable && gave_up {
            format!(" (gave up after {attempt} attempts)")
        } else {
            String::new()
        };
        let summary = failure.summary + &suffix;
        let event = DocumentEvent::ProcessingFailed {
            stage: failure.stage,
            reason: failure.reason + &suffix,
            // Once retries stop, a retry can no longer happen on its own, and
            // the status should say so.
            retryable: !gave_up,
        };
        let p = processor.clone();
        sequence = journal
            .step("record failure", move || async move {
                append_once(p.events.as_ref(), document_id, sequence, &[event]).await
            })
            .await?;
        tracing::warn!(%document_id, attempt, gave_up, reason = %summary, "processing attempt failed");
        if gave_up {
            record_error(&Span::current(), "gave_up");
            record_settled(&loaded, attempt);
            // Restate keeps this message, and its SDK logs it.
            return Err(StepError::Terminal(summary));
        }
        journal.sleep(processor.retry.backoff(attempt)).await?;
    }
    unreachable!("the last attempt always returns")
}

/// Records a successful extraction, reconciles it and marks it complete.
async fn complete(
    journal: &impl Journal,
    processor: &Arc<Processor>,
    document_id: DocumentId,
    sequence: u64,
    extraction: Extraction,
) -> Result<Summary, StepError> {
    let kind = extraction.kind;
    let fields = extraction.fields.clone();

    let p = processor.clone();
    let sequence = journal
        .step("record extraction", move || async move {
            let events = extraction.into_events();
            append_once(p.events.as_ref(), document_id, sequence, &events).await
        })
        .await?;

    // The clock is read inside the step, so a replay on another day still
    // sees the date the rules were checked against.
    let config = processor.reconcile;
    let reconciliation: Reconciliation = journal
        .step("reconcile", move || async move {
            Ok(reconcile(kind, &fields, Utc::now().date_naive(), &config))
        })
        .await?;

    let p = processor.clone();
    let mut events = reconciliation.flag_events();
    events.push(DocumentEvent::ExtractionCompleted);
    journal
        .step("complete", move || async move {
            append_once(p.events.as_ref(), document_id, sequence, &events).await
        })
        .await?;
    tracing::info!(%document_id, ?kind, pending = reconciliation.pending.len(), "document processed");
    let span = Span::current();
    span.record("docflow.document.kind", format!("{kind:?}").to_lowercase());
    let pending = i64::try_from(reconciliation.pending.len()).unwrap_or(i64::MAX);
    span.record("docflow.fields.pending", pending);
    Ok(Summary::Processed {
        kind,
        pending: reconciliation.pending,
    })
}

async fn load(processor: &Processor, document_id: DocumentId) -> Result<Loaded, StepError> {
    let stream = processor
        .events
        .load(document_id)
        .await
        .map_err(|error| store_error(&error))?;
    if stream.is_empty() {
        return Err(StepError::Terminal(format!(
            "no document with id {document_id}"
        )));
    }
    let state = DocumentState::from_events(stream.iter().map(|recorded| &recorded.event))
        .map_err(|error| StepError::Terminal(format!("document {document_id}: {error}")))?;
    Ok(Loaded {
        sha256: state.document.sha256,
        version: state.version,
        extraction_completed: state.extraction_completed,
        uploaded_at: Some(state.document.uploaded_at),
    })
}

/// Fetches the page and asks the model. The bytes are read here rather than
/// in `load`, so megabytes of image never go into the journal: only the
/// extraction does.
async fn extract(processor: &Processor, sha256: &str) -> Result<Attempt, StepError> {
    let missing = |reason: String| Attempt::Failed {
        failure: Failure {
            stage: Stage::Ingest,
            summary: reason.clone(),
            reason,
            retryable: false,
        },
    };
    let Some(hash) = ContentHash::from_hex(sha256) else {
        return Ok(missing(format!("`{sha256}` is not a SHA-256 hash")));
    };
    let bytes = processor
        .blobs
        .get(hash)
        .await
        .map_err(|error| StepError::Transient(error.to_string()))?;
    let Some(bytes) = bytes else {
        return Ok(missing(format!("the stored file {sha256} is missing")));
    };
    let result = match PageImage::new(bytes) {
        Ok(page) => processor.extractor.extract(&page, None).await,
        Err(error) => Err(error),
    };
    Ok(match result {
        Ok(extraction) => Attempt::Extracted { extraction },
        Err(error) => Attempt::Failed {
            failure: Failure::new(&error, processor.log_content),
        },
    })
}
