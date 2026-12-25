//! Workflow tests with in-memory stores, a fake extractor and a local journal.

use std::future::Future;
use std::io::{self, Write};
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
use tracing::instrument::WithSubscriber;
use tracing::{Instrument, Span};

use crate::append::append_once;
use crate::journal::{Journal, StepError, traced};
use crate::process::{self, Processor, RetryPolicy, Summary, process};

/// The start of a 16 x 16 PNG: enough to check its size, not to decode.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x10\0\0\0\x10\x08\x02\0\0\0crc.\0\0\0\0IDATSPECIMEN receipt";
/// A right answer for specimen 001.
const PERFECT: &str = include_str!("../../../fixtures/model-outputs/specimen-receipt-001.json");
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

struct Harness<E = FakeExtractor> {
    events: Arc<InMemoryEventStore>,
    blobs: Arc<InMemoryBlobStore>,
    extractor: Arc<E>,
    journal: LocalJournal,
}

impl<E: Extractor + 'static> Harness<E> {
    fn new(extractor: E) -> Self {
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
        let processor = Processor {
            events: self.events.clone(),
            blobs: self.blobs.clone(),
            extractor: self.extractor.clone(),
            reconcile: ReconcileConfig::new(threshold()),
            retry: RetryPolicy {
                max_attempts: 3,
                initial_backoff: Duration::from_secs(1),
                max_backoff: Duration::from_mins(1),
            },
            log_content: false,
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

/// Answers every page with the same text, through the real parser.
struct Answers(String);

#[async_trait]
impl Extractor for Answers {
    async fn extract(
        &self,
        _: &PageImage,
        hint: Option<DocumentKind>,
    ) -> Result<Extraction, ExtractError> {
        docflow_extract::schema::parse_page(&self.0, hint, "fake".into())
    }
}

/// Collects what the log subscriber prints.
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut logs = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        logs.extend(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Runs a page whose answer is rejected for its date. Returns everything
/// logged, at every level, and the error handed to Restate.
async fn rejected_answer(log_content: bool) -> (String, String, Vec<DocumentEvent>) {
    let answer = PERFECT.replace("2026-12-19", "2026-02-30");
    let harness = Harness::new(Answers(answer));
    let id = harness.upload(PNG).await;
    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    let processor = Processor {
        events: harness.events.clone(),
        blobs: harness.blobs.clone(),
        extractor: harness.extractor.clone(),
        reconcile: ReconcileConfig::new(threshold()),
        retry: RetryPolicy::default(),
        log_content,
    };
    let error = process(&harness.journal, Arc::new(processor), id)
        .instrument(process::span(id))
        .with_subscriber(subscriber)
        .await
        .unwrap_err();
    let logs = logs
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let logs = String::from_utf8(logs).unwrap();
    (logs, error.to_string(), harness.log(id).await)
}

#[tokio::test]
async fn document_content_stays_out_of_logs_and_restate_errors() {
    let (logs, error, events) = rejected_answer(false).await;

    // The Restate SDK logs a handler's error, and the server keeps it.
    for text in [&logs, &error] {
        assert!(text.contains("violates the schema"), "{text}");
        assert!(!text.contains("LANTERN"), "{text}");
        assert!(!text.contains("2026-02-30"), "{text}");
    }
    // The document's own log still says exactly what was wrong.
    assert!(events.iter().any(|event| matches!(
        event,
        DocumentEvent::ProcessingFailed { reason, .. } if reason.contains("2026-02-30")
    )));
}

#[tokio::test]
async fn document_content_is_logged_when_asked_for() {
    let (logs, error, _) = rejected_answer(true).await;
    assert!(logs.contains("LANTERN"), "{logs}");
    assert!(!error.contains("2026-02-30"), "{error}");
}

/// What still holds when a model obeys text printed on the page, as on
/// specimen 004, and claims to be certain. The prompt asks it not to; this is
/// the part that doesn't depend on the model.
#[tokio::test]
async fn an_obeyed_instruction_is_caught_only_where_a_rule_covers_the_value() {
    let answer = include_str!("../../../fixtures/model-outputs/specimen-receipt-004.json");
    let run = async |from: &str, to: &str| {
        let obeyed = answer.replace(from, to);
        assert_ne!(obeyed, answer);
        let harness = Harness::new(Answers(obeyed));
        let id = harness.upload(PNG).await;
        harness.run(id).await.unwrap()
    };

    // The items no longer add up, so a person looks however sure the model is.
    let total = run(r#""value": "24.00""#, r#""value": "1.00""#).await;
    assert!(
        matches!(&total, Summary::Processed { pending, .. } if pending == &["total"]),
        "{total:?}"
    );
    // Nothing checks a name. docs/threat-model.md says so.
    let merchant = run("PAPER PLANE STATIONERS", "SOMEONE ELSE LTD").await;
    assert!(
        matches!(&merchant, Summary::Processed { pending, .. } if pending.is_empty()),
        "{merchant:?}"
    );
}
