//! Workflow tests with in-memory stores, a fake extractor and a local journal.

use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{NaiveDate, Utc};
use docflow_core::events::{DocumentEvent, Stage};
use docflow_core::reconcile::Rule;
use docflow_core::{
    Confidence, Document, DocumentId, DocumentKind, DocumentState, DocumentStatus, ExtractedField,
    FieldValue, ReconcileConfig,
};
use docflow_extract::{ExtractError, Extraction, Extractor, FakeExtractor, PageImage};
use docflow_store::{BlobStore, ContentHash, EventStore, InMemoryBlobStore, InMemoryEventStore};
use docflow_telemetry::testing::{Capture, attribute, integer};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tracing::{Instrument, Span};

use crate::append::append_once;
use crate::journal::{Journal, StepError, traced};
use crate::process::{self, Processor, RetryPolicy, Summary, process};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nSPECIMEN receipt";
const PDF: &[u8] = b"%PDF-1.7\nSPECIMEN";

/// Runs steps directly and records what ran. Errors are returned as they
/// are; Restate's retrying of transient errors is its own concern.
#[derive(Default)]
struct LocalJournal {
    steps: Mutex<Vec<&'static str>>,
    sleeps: Mutex<Vec<Duration>>,
}

impl LocalJournal {
    fn steps(&self) -> Vec<&'static str> {
        self.steps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn sleeps(&self) -> Vec<Duration> {
        self.sleeps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Journal for LocalJournal {
    fn step<T, F, Fut>(
        &self,
        name: &'static str,
        step: F,
    ) -> impl Future<Output = Result<T, StepError>> + Send
    where
        T: Serialize + DeserializeOwned + Send + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, StepError>> + Send + 'static,
    {
        self.steps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(name);
        let parent = Span::current();
        async move {
            let value = traced(&parent, name, step()).await?;
            // Round-trip through JSON, as the real journal does, so a value
            // that can't be replayed fails here.
            let json = serde_json::to_vec(&value).expect("journaled values serialise");
            Ok(serde_json::from_slice(&json).expect("journaled values deserialise"))
        }
    }

    fn sleep(&self, duration: Duration) -> impl Future<Output = Result<(), StepError>> + Send {
        self.sleeps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(duration);
        async { Ok(()) }
    }
}

struct Harness {
    events: Arc<InMemoryEventStore>,
    blobs: Arc<InMemoryBlobStore>,
    extractor: Arc<FakeExtractor>,
    journal: LocalJournal,
}

impl Harness {
    fn new(extractor: FakeExtractor) -> Self {
        Self {
            events: Arc::default(),
            blobs: Arc::default(),
            extractor: Arc::new(extractor),
            journal: LocalJournal::default(),
        }
    }

    async fn upload(&self, bytes: &'static [u8]) -> DocumentId {
        let hash = ContentHash::of(bytes);
        self.blobs
            .put(hash, bytes.into(), "image/png")
            .await
            .unwrap();
        let id = DocumentId::new();
        let document = Document {
            id,
            filename: "specimen.png".into(),
            content_type: "image/png".into(),
            sha256: hash.to_hex(),
            size_bytes: bytes.len() as u64,
            uploaded_at: Utc::now(),
        };
        self.events
            .append(id, 0, &[DocumentEvent::Uploaded { document }])
            .await
            .unwrap();
        id
    }

    async fn run(&self, id: DocumentId) -> Result<Summary, StepError> {
        self.run_with(self.extractor.clone(), id).await
    }

    async fn run_with(
        &self,
        extractor: Arc<dyn Extractor>,
        id: DocumentId,
    ) -> Result<Summary, StepError> {
        let processor = Processor {
            events: self.events.clone(),
            blobs: self.blobs.clone(),
            extractor,
            reconcile: ReconcileConfig::new(threshold()),
            retry: RetryPolicy {
                max_attempts: 3,
                initial_backoff: Duration::from_secs(1),
                max_backoff: Duration::from_mins(1),
            },
        };
        process(&self.journal, Arc::new(processor), id)
            .instrument(process::span(id))
            .await
    }

    async fn log(&self, id: DocumentId) -> Vec<DocumentEvent> {
        let stream = self.events.load(id).await.unwrap();
        stream.into_iter().map(|recorded| recorded.event).collect()
    }

    async fn status(&self, id: DocumentId) -> DocumentStatus {
        DocumentState::from_events(&self.log(id).await)
            .unwrap()
            .status(threshold())
    }
}

/// Stands in for the API losing Restate's reply: while the model is working,
/// and so after the workflow loaded the stream, the API records that
/// processing never started.
struct StartReportedLost {
    events: Arc<InMemoryEventStore>,
    id: DocumentId,
    inner: Arc<FakeExtractor>,
}

#[async_trait]
impl Extractor for StartReportedLost {
    async fn extract(
        &self,
        page: &PageImage,
        hint: Option<DocumentKind>,
    ) -> Result<Extraction, ExtractError> {
        if self.inner.calls() == 0 {
            self.events
                .append(self.id, 1, &[start_failure()])
                .await
                .expect("the workflow has appended nothing yet");
        }
        self.inner.extract(page, hint).await
    }
}

/// What the API appends when it can't confirm that Restate took the document.
fn start_failure() -> DocumentEvent {
    DocumentEvent::start_failed("could not start processing: operation timed out".into())
}

fn threshold() -> Confidence {
    Confidence::new(0.9).unwrap()
}

fn money(name: &str, amount_minor: i64) -> ExtractedField {
    ExtractedField {
        name: name.into(),
        value: FieldValue::Money {
            amount_minor,
            currency: "GBP".into(),
        },
        raw_text: "SPECIMEN".into(),
        confidence: Confidence::new(0.97).unwrap(),
        evidence: vec![],
    }
}

/// A confident SPECIMEN receipt whose lines add up to `total`, or not.
fn receipt(total: i64) -> Extraction {
    let date = ExtractedField {
        name: "date".into(),
        value: FieldValue::Date(NaiveDate::from_ymd_opt(2026, 12, 19).unwrap()),
        raw_text: "19/12/2026".into(),
        confidence: Confidence::new(0.95).unwrap(),
        evidence: vec![],
    };
    Extraction {
        kind: DocumentKind::Receipt,
        confidence: Confidence::new(0.99).unwrap(),
        fields: vec![
            date,
            money("line_items[0].amount", 350),
            money("line_items[1].amount", 425),
            money("total", total),
        ],
        model: "fake".into(),
    }
}

fn failures(log: &[DocumentEvent]) -> Vec<(Stage, bool)> {
    log.iter()
        .filter_map(|event| match event {
            DocumentEvent::ProcessingFailed {
                stage, retryable, ..
            } => Some((*stage, *retryable)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_consistent_receipt_is_recorded_and_auto_approved() {
    let harness = Harness::new(FakeExtractor::new(receipt(775)));
    let id = harness.upload(PNG).await;

    let summary = harness.run(id).await.unwrap();

    assert_eq!(
        summary,
        Summary::Processed {
            kind: DocumentKind::Receipt,
            pending: vec![]
        }
    );
    let log = harness.log(id).await;
    assert!(matches!(log[1], DocumentEvent::Classified { .. }));
    assert_eq!(log.last(), Some(&DocumentEvent::ExtractionCompleted));
    assert_eq!(log.len(), 1 + 1 + 4 + 1);
    assert_eq!(harness.status(id).await, DocumentStatus::Ready);
    assert_eq!(
        harness.journal.steps(),
        [
            "load",
            "extract",
            "record extraction",
            "reconcile",
            "complete"
        ]
    );
}

#[tokio::test]
async fn a_rule_violation_flags_the_field_instead_of_failing() {
    let harness = Harness::new(FakeExtractor::new(receipt(1775)));
    let id = harness.upload(PNG).await;

    let summary = harness.run(id).await.unwrap();

    assert!(matches!(summary, Summary::Processed { pending, .. } if pending == ["total"]));
    let log = harness.log(id).await;
    assert!(log.iter().any(|event| matches!(
        event,
        DocumentEvent::FieldFlagged { field_name, rule: Rule::LineItemsMatchTotal, .. }
            if field_name == "total"
    )));
    assert_eq!(
        harness.status(id).await,
        DocumentStatus::NeedsReview {
            pending_fields: vec!["total".into()]
        }
    );
}

#[tokio::test]
async fn a_failed_attempt_is_recorded_then_retried_after_a_backoff() {
    let harness = Harness::new(FakeExtractor::new(receipt(775)).failing(1));
    let id = harness.upload(PNG).await;

    harness.run(id).await.unwrap();

    let log = harness.log(id).await;
    assert_eq!(failures(&log), vec![(Stage::Extraction, true)]);
    assert!(matches!(log[1], DocumentEvent::ProcessingFailed { .. }));
    assert_eq!(harness.extractor.calls(), 2);
    assert_eq!(harness.journal.sleeps(), vec![Duration::from_secs(1)]);
    // The later success clears the failure.
    assert_eq!(harness.status(id).await, DocumentStatus::Ready);
}

#[tokio::test]
async fn retries_stop_after_the_last_attempt_and_the_failure_stays_visible() {
    let harness = Harness::new(FakeExtractor::new(receipt(775)).failing(10));
    let id = harness.upload(PNG).await;

    let error = harness.run(id).await.unwrap_err();

    assert!(
        matches!(&error, StepError::Terminal(reason) if reason.contains("gave up after 3 attempts")),
        "{error:?}"
    );
    let log = harness.log(id).await;
    assert_eq!(
        failures(&log),
        vec![
            (Stage::Extraction, true),
            (Stage::Extraction, true),
            (Stage::Extraction, false)
        ]
    );
    assert_eq!(
        harness.journal.sleeps(),
        vec![Duration::from_secs(1), Duration::from_secs(2)]
    );
    assert!(matches!(
        harness.status(id).await,
        DocumentStatus::Failed {
            retryable: false,
            ..
        }
    ));
}

#[tokio::test]
async fn an_unsupported_file_fails_at_once_without_calling_the_model() {
    let harness = Harness::new(FakeExtractor::new(receipt(775)));
    let id = harness.upload(PDF).await;

    let error = harness.run(id).await.unwrap_err();

    assert!(matches!(error, StepError::Terminal(_)));
    assert_eq!(
        failures(&harness.log(id).await),
        vec![(Stage::Extraction, false)]
    );
    assert_eq!(harness.extractor.calls(), 0);
    assert_eq!(harness.journal.sleeps(), Vec::<Duration>::new());
}

#[tokio::test]
async fn processing_a_document_twice_changes_nothing() {
    let harness = Harness::new(FakeExtractor::new(receipt(775)));
    let id = harness.upload(PNG).await;
    harness.run(id).await.unwrap();
    let before = harness.log(id).await;

    assert_eq!(harness.run(id).await.unwrap(), Summary::AlreadyProcessed);
    assert_eq!(harness.log(id).await, before);
    assert_eq!(harness.extractor.calls(), 1);
}

#[tokio::test]
async fn an_unknown_document_is_a_terminal_error() {
    let harness = Harness::new(FakeExtractor::new(receipt(775)));
    let error = harness.run(DocumentId::new()).await.unwrap_err();
    assert!(matches!(error, StepError::Terminal(reason) if reason.contains("no document")));
}

#[tokio::test]
async fn a_repeated_append_is_recognised_and_a_competing_one_is_not() {
    let harness = Harness::new(FakeExtractor::new(receipt(775)));
    let id = harness.upload(PNG).await;
    let events = [DocumentEvent::ExtractionCompleted];

    // A step that appended, crashed before its result was journaled, and ran again.
    assert_eq!(
        append_once(harness.events.as_ref(), id, 1, &events).await,
        Ok(2)
    );
    assert_eq!(
        append_once(harness.events.as_ref(), id, 1, &events).await,
        Ok(2)
    );
    assert_eq!(harness.log(id).await.len(), 2);

    let other = [DocumentEvent::ProcessingFailed {
        stage: Stage::Extraction,
        reason: "SPECIMEN".into(),
        retryable: true,
    }];
    let result = append_once(harness.events.as_ref(), id, 1, &other).await;
    assert!(matches!(result, Err(StepError::Terminal(_))), "{result:?}");
}

#[tokio::test]
async fn a_start_wrongly_reported_as_failed_does_not_stop_the_workflow() {
    // Whether the first thing the workflow records is a result or a failed attempt.
    for failures_first in [0, 1] {
        let harness = Harness::new(FakeExtractor::new(receipt(775)).failing(failures_first));
        let id = harness.upload(PNG).await;
        let extractor = Arc::new(StartReportedLost {
            events: harness.events.clone(),
            id,
            inner: harness.extractor.clone(),
        });

        harness.run_with(extractor, id).await.unwrap();

        // The API's event stays in the log, and the later success clears it.
        assert_eq!(harness.log(id).await[1], start_failure());
        assert_eq!(harness.status(id).await, DocumentStatus::Ready);
    }
}

#[tokio::test]
async fn an_append_after_a_start_failure_is_still_only_written_once() {
    let harness = Harness::new(FakeExtractor::new(receipt(775)));
    let id = harness.upload(PNG).await;
    let store = harness.events.as_ref();
    store.append(id, 1, &[start_failure()]).await.unwrap();
    let events = receipt(775).into_events();
    let last = 2 + events.len() as u64;

    // The second call is the step running again after a crash.
    assert_eq!(append_once(store, id, 1, &events).await, Ok(last));
    assert_eq!(append_once(store, id, 1, &events).await, Ok(last));
    assert_eq!(harness.log(id).await.len() as u64, last);

    // Skipping a start failure doesn't let another writer's events through.
    let other = [DocumentEvent::ExtractionCompleted];
    let result = append_once(store, id, 1, &other).await;
    assert!(matches!(result, Err(StepError::Terminal(_))), "{result:?}");
}

/// While the model is working on the first run, someone re-drives the document
/// and the new run finishes.
struct ReDriven {
    events: Arc<InMemoryEventStore>,
    blobs: Arc<InMemoryBlobStore>,
    id: DocumentId,
    old: Arc<FakeExtractor>,
    new: Arc<FakeExtractor>,
}

#[async_trait]
impl Extractor for ReDriven {
    async fn extract(
        &self,
        page: &PageImage,
        hint: Option<DocumentKind>,
    ) -> Result<Extraction, ExtractError> {
        let request = DocumentEvent::ReprocessingRequested {
            requested_by: "kenneth".into(),
        };
        self.events.append(self.id, 1, &[request]).await.unwrap();
        let second = Harness {
            events: self.events.clone(),
            blobs: self.blobs.clone(),
            extractor: self.new.clone(),
            journal: LocalJournal::default(),
        };
        Box::pin(second.run(self.id)).await.unwrap();
        self.old.extract(page, hint).await
    }
}

#[tokio::test]
async fn a_run_that_was_re_driven_can_no_longer_write() {
    // Whether the old run comes back with an answer or a failure.
    for old_failures in [0, 1] {
        let harness = Harness::new(FakeExtractor::new(receipt(775)));
        let id = harness.upload(PNG).await;
        let re_driven = Arc::new(ReDriven {
            events: harness.events.clone(),
            blobs: harness.blobs.clone(),
            id,
            old: Arc::new(FakeExtractor::new(receipt(1775)).failing(old_failures)),
            new: harness.extractor.clone(),
        });

        let error = harness.run_with(re_driven, id).await.unwrap_err();

        assert!(matches!(error, StepError::Terminal(_)), "{error:?}");
        // One extraction, from the new run, and nothing after it.
        let log = harness.log(id).await;
        assert_eq!(log.len(), 1 + 1 + 1 + 4 + 1);
        assert_eq!(harness.status(id).await, DocumentStatus::Ready);
    }
}

#[test]
fn backoff_doubles_up_to_the_cap() {
    let policy = RetryPolicy {
        max_attempts: 10,
        initial_backoff: Duration::from_secs(5),
        max_backoff: Duration::from_secs(30),
    };
    let waits: Vec<u64> = (1..=5).map(|n| policy.backoff(n).as_secs()).collect();
    assert_eq!(waits, [5, 10, 20, 30, 30]);
}

#[tokio::test]
async fn a_run_is_traced_with_its_steps_and_latency() {
    let capture = Capture::start();
    let harness = Harness::new(FakeExtractor::new(receipt(1230)).failing(1));
    let id = harness.upload(PNG).await;

    harness.run(id).await.unwrap();

    let run = capture.span("process_document");
    assert_eq!(attribute(&run, "document.id"), Some(id.to_string()));
    assert_eq!(integer(&run, "docflow.attempts"), Some(2));
    assert!(integer(&run, "docflow.document.latency_ms").is_some_and(|ms| ms >= 0));
    for step in ["load", "extract", "record failure", "reconcile", "complete"] {
        let step = capture.span(step);
        assert_eq!(step.parent_span_id, run.span_context.span_id());
    }
}

#[tokio::test]
async fn giving_up_is_traced_as_an_error() {
    let capture = Capture::start();
    let harness = Harness::new(FakeExtractor::new(receipt(1230)).failing(3));
    let id = harness.upload(PNG).await;

    harness.run(id).await.unwrap_err();

    let run = capture.span("process_document");
    assert_eq!(attribute(&run, "error.type").as_deref(), Some("gave_up"));
}
