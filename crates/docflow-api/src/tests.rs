//! Handler tests, driven in-process against in-memory stores.

use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode, header};
use bytes::Bytes;
use chrono::{NaiveDate, TimeDelta};
use docflow_core::events::{DocumentEvent, RecordedEvent, ReviewDecision, Stage};
use docflow_core::{Confidence, DocumentId, DocumentKind, ExtractedField, FieldValue};
use docflow_store::{
    BlobStore, BlobStoreError, ContentHash, EventStore, EventStoreError, InMemoryBlobStore,
    InMemoryEventStore, PutOutcome,
};
use docflow_telemetry::testing::{Capture, attribute, integer};
use serde_json::Value;
use tokio::sync::Barrier;
use tower::ServiceExt;

use crate::processing::{Processing, Run, StartError};
use crate::{AppState, app};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nSPECIMEN not a real image";
const PDF: &[u8] = b"%PDF-1.7\nSPECIMEN not a real document";
const BOUNDARY: &str = "docflow-test-boundary";

/// A store whose backend is down, for failure paths.
struct Down;

#[async_trait]
impl EventStore for Down {
    async fn append(
        &self,
        _: DocumentId,
        _: u64,
        _: &[DocumentEvent],
    ) -> Result<Vec<RecordedEvent>, EventStoreError> {
        Err(EventStoreError::Backend("connection refused".into()))
    }
    async fn load(&self, _: DocumentId) -> Result<Vec<RecordedEvent>, EventStoreError> {
        Err(EventStoreError::Backend("connection refused".into()))
    }
    async fn ping(&self) -> Result<(), EventStoreError> {
        Err(EventStoreError::Backend("connection refused".into()))
    }
}

#[async_trait]
impl BlobStore for Down {
    async fn put(&self, _: ContentHash, _: Bytes, _: &str) -> Result<PutOutcome, BlobStoreError> {
        Err(BlobStoreError::Backend("connection refused".into()))
    }
    async fn get(&self, _: ContentHash) -> Result<Option<Bytes>, BlobStoreError> {
        Err(BlobStoreError::Backend("connection refused".into()))
    }
    async fn ping(&self) -> Result<(), BlobStoreError> {
        Err(BlobStoreError::Backend("connection refused".into()))
    }
}

/// Records which runs were started, or refuses to start any.
#[derive(Default)]
struct Starts {
    runs: Mutex<Vec<Run>>,
    refuse: bool,
}

#[async_trait]
impl Processing for Starts {
    async fn start(&self, run: Run) -> Result<(), StartError> {
        if self.refuse {
            return Err(StartError("Restate ingress returned 503".into()));
        }
        self.runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(run);
        Ok(())
    }
}

/// Restate accepted the start but its reply was lost, and by the time the API
/// gave up waiting the worker had already recorded something.
struct ReplyLost(Arc<InMemoryEventStore>);

#[async_trait]
impl Processing for ReplyLost {
    async fn start(&self, run: Run) -> Result<(), StartError> {
        let classified = DocumentEvent::Classified {
            kind: DocumentKind::Receipt,
            confidence: Confidence::new(0.99).unwrap(),
            model: "fake".into(),
        };
        self.0
            .append(run.document_id, run.requested_at, &[classified])
            .await
            .unwrap();
        Err(StartError("operation timed out".into()))
    }
}

/// Makes two requests read the same version before either can append.
struct ReadTogether {
    inner: Arc<InMemoryEventStore>,
    barrier: Barrier,
}

#[async_trait]
impl EventStore for ReadTogether {
    async fn append(
        &self,
        id: DocumentId,
        expected: u64,
        events: &[DocumentEvent],
    ) -> Result<Vec<RecordedEvent>, EventStoreError> {
        self.inner.append(id, expected, events).await
    }
    async fn load(&self, id: DocumentId) -> Result<Vec<RecordedEvent>, EventStoreError> {
        let stream = self.inner.load(id).await;
        self.barrier.wait().await;
        stream
    }
    async fn ping(&self) -> Result<(), EventStoreError> {
        self.inner.ping().await
    }
}

struct Harness {
    events: Arc<InMemoryEventStore>,
    blobs: Arc<InMemoryBlobStore>,
    starts: Arc<Starts>,
}

impl Harness {
    fn new() -> Self {
        Self {
            events: Arc::default(),
            blobs: Arc::default(),
            starts: Arc::default(),
        }
    }

    fn state(&self) -> AppState {
        state_full(
            self.events.clone(),
            self.blobs.clone(),
            1024 * 1024,
            self.starts.clone(),
        )
    }

    fn app(&self) -> Router {
        app(self.state())
    }

    /// The document and requesting event of each run started.
    fn started(&self) -> Vec<(DocumentId, u64)> {
        let runs = self.starts.runs.lock().unwrap();
        runs.iter()
            .map(|run| (run.document_id, run.requested_at))
            .collect()
    }

    async fn uploaded(&self) -> DocumentId {
        let reply = send(self.app(), upload_request("file", None, PNG)).await;
        reply.body["id"].as_str().unwrap().parse().unwrap()
    }

    /// A document whose worker gave up after storing part of its work.
    async fn gave_up(&self) -> DocumentId {
        let id = self.uploaded().await;
        let events = [
            DocumentEvent::Classified {
                kind: DocumentKind::Receipt,
                confidence: Confidence::new(0.99).unwrap(),
                model: "fake".into(),
            },
            DocumentEvent::ProcessingFailed {
                stage: Stage::Extraction,
                reason: "model timed out (gave up after 3 attempts)".into(),
                retryable: false,
            },
        ];
        self.events.append(id, 1, &events).await.unwrap();
        id
    }

    /// A document that has been extracted: `merchant` is confident, `date`
    /// is not, so the document waits for review.
    async fn extracted(&self) -> DocumentId {
        let reply = send(self.app(), upload_request("file", None, PNG)).await;
        let id: DocumentId = reply.body["id"].as_str().unwrap().parse().unwrap();
        let field = |name: &str, value, confidence| DocumentEvent::FieldExtracted {
            field: ExtractedField {
                name: name.into(),
                value,
                raw_text: "SPECIMEN".into(),
                confidence: Confidence::new(confidence).unwrap(),
                evidence: vec![],
            },
            model: "fake".into(),
        };
        let date = NaiveDate::from_ymd_opt(2026, 12, 19).unwrap();
        let events = [
            field("merchant", FieldValue::Text("SPECIMEN BAKERY".into()), 0.97),
            field("date", FieldValue::Date(date), 0.41),
            DocumentEvent::ExtractionCompleted,
        ];
        self.events.append(id, 1, &events).await.unwrap();
        id
    }
}

fn app_with(
    events: Arc<dyn EventStore>,
    blobs: Arc<dyn BlobStore>,
    max_upload_bytes: usize,
) -> Router {
    app_full(events, blobs, max_upload_bytes, Arc::new(Starts::default()))
}

fn app_full(
    events: Arc<dyn EventStore>,
    blobs: Arc<dyn BlobStore>,
    max_upload_bytes: usize,
    processing: Arc<dyn Processing>,
) -> Router {
    app(state_full(events, blobs, max_upload_bytes, processing))
}

fn state_full(
    events: Arc<dyn EventStore>,
    blobs: Arc<dyn BlobStore>,
    max_upload_bytes: usize,
    processing: Arc<dyn Processing>,
) -> AppState {
    AppState {
        events,
        blobs,
        processing,
        max_upload_bytes,
        auto_approve: Confidence::new(0.9).unwrap(),
        stuck_after: TimeDelta::minutes(15),
    }
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

async fn send(app: Router, request: Request<Body>) -> Reply {
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    Reply {
        status,
        headers,
        body,
    }
}

fn review(id: DocumentId, field: &str, body: &Value) -> Request<Body> {
    Request::post(format!("/documents/{id}/fields/{field}/review"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn reprocess(id: DocumentId) -> Request<Body> {
    Request::post(format!("/documents/{id}/reprocess"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"requested_by": "kenneth"}"#))
        .unwrap()
}

fn get(path: &str) -> Request<Body> {
    Request::get(path).body(Body::empty()).unwrap()
}

/// A multipart request with one part named `part_name`.
fn upload_request(part_name: &str, content_type: Option<&str>, bytes: &[u8]) -> Request<Body> {
    let mut body = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{part_name}\"; filename=\"specimen\"\r\n"
    )
    .into_bytes();
    if let Some(content_type) = content_type {
        body.extend(format!("Content-Type: {content_type}\r\n").bytes());
    }
    body.extend(b"\r\n");
    body.extend(bytes);
    body.extend(format!("\r\n--{BOUNDARY}--\r\n").bytes());
    Request::post("/documents")
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(Body::from(body))
        .unwrap()
}

fn assert_problem(reply: &Reply, status: StatusCode) {
    assert_eq!(reply.status, status, "{:?}", reply.body);
    assert_eq!(
        reply.headers[header::CONTENT_TYPE],
        "application/problem+json"
    );
    assert_eq!(reply.body["status"], status.as_u16());
    assert!(reply.body["detail"].is_string());
}

#[tokio::test]
async fn healthz_reports_ok_and_version() {
    let reply = send(Harness::new().app(), get("/healthz")).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.body["status"], "ok");
    assert_eq!(reply.body["version"], env!("CARGO_PKG_VERSION"));
}

#[tokio::test]
async fn readyz_checks_both_stores() {
    let harness = Harness::new();
    let ready = send(harness.app(), get("/readyz")).await;
    assert_eq!(ready.status, StatusCode::OK);
    assert_eq!(ready.body["status"], "ready");

    let app = app_with(harness.events.clone(), Arc::new(Down), 1024);
    let degraded = send(app, get("/readyz")).await;
    assert_eq!(degraded.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(degraded.body["checks"]["postgres"], "ok");
    assert_eq!(degraded.body["checks"]["object_storage"], "unavailable");
}

#[tokio::test]
async fn unknown_routes_return_404() {
    let reply = send(Harness::new().app(), get("/nope")).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_upload_is_stored_recorded_and_readable() {
    let harness = Harness::new();
    let reply = send(
        harness.app(),
        upload_request("file", Some("image/png"), PNG),
    )
    .await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{:?}", reply.body);
    let id = reply.body["id"].as_str().unwrap().to_owned();
    assert_eq!(reply.headers[header::LOCATION], format!("/documents/{id}"));
    assert_eq!(reply.body["sha256"], ContentHash::of(PNG).to_hex());
    assert_eq!(reply.body["deduplicated"], false);

    let (stored, content_type) = harness.blobs.get(ContentHash::of(PNG)).unwrap();
    assert_eq!(stored, PNG);
    assert_eq!(content_type, "image/png");

    let doc = send(harness.app(), get(&format!("/documents/{id}"))).await;
    assert_eq!(doc.status, StatusCode::OK);
    assert_eq!(doc.body["status"], "received");
    assert_eq!(doc.body["version"], 1);
    assert_eq!(doc.body["document"]["filename"], "specimen");
    assert_eq!(doc.body["document"]["size_bytes"], PNG.len());
}

#[tokio::test]
async fn identical_uploads_get_new_ids_but_share_storage() {
    let harness = Harness::new();
    let first = send(harness.app(), upload_request("file", None, PDF)).await;
    let second = send(harness.app(), upload_request("file", None, PDF)).await;

    assert_ne!(first.body["id"], second.body["id"]);
    assert_eq!(first.body["deduplicated"], false);
    assert_eq!(second.body["deduplicated"], true);
    assert_eq!(harness.blobs.len(), 1);
}

#[tokio::test]
async fn files_outside_the_allow_list_are_rejected() {
    let harness = Harness::new();
    let gif = send(
        harness.app(),
        upload_request("file", Some("image/gif"), b"GIF89a...."),
    )
    .await;
    assert_problem(&gif, StatusCode::UNSUPPORTED_MEDIA_TYPE);

    // A PDF that claims to be a PNG is refused: the claim and the bytes disagree.
    let mislabelled = send(
        harness.app(),
        upload_request("file", Some("image/png"), PDF),
    )
    .await;
    assert_problem(&mislabelled, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(harness.blobs.len(), 0);
}

#[tokio::test]
async fn oversized_uploads_are_rejected() {
    let harness = Harness::new();
    let limit = 64;
    // Just over the file limit, and far over the whole-body limit.
    for size in [limit + 1, 64 * 1024] {
        let mut bytes = PNG.to_vec();
        bytes.resize(size, b'x');
        let app = app_with(harness.events.clone(), harness.blobs.clone(), limit);
        let reply = send(app, upload_request("file", None, &bytes)).await;
        assert_problem(&reply, StatusCode::PAYLOAD_TOO_LARGE);
    }
    assert_eq!(harness.blobs.len(), 0);
}

#[tokio::test]
async fn malformed_uploads_are_client_errors() {
    let harness = Harness::new();
    let no_file = send(harness.app(), upload_request("attachment", None, PNG)).await;
    assert_problem(&no_file, StatusCode::BAD_REQUEST);

    let empty = send(harness.app(), upload_request("file", None, b"")).await;
    assert_problem(&empty, StatusCode::BAD_REQUEST);

    let not_multipart = Request::post("/documents")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let reply = send(harness.app(), not_multipart).await;
    assert!(reply.status.is_client_error());
    assert_eq!(
        reply.headers[header::CONTENT_TYPE],
        "application/problem+json"
    );
}

#[tokio::test]
async fn storage_outages_are_503_not_success() {
    let harness = Harness::new();
    let no_blobs = app_with(harness.events.clone(), Arc::new(Down), 1024);
    let reply = send(no_blobs, upload_request("file", None, PNG)).await;
    assert_problem(&reply, StatusCode::SERVICE_UNAVAILABLE);

    let no_events = app_with(Arc::new(Down), harness.blobs.clone(), 1024);
    let reply = send(no_events, upload_request("file", None, PNG)).await;
    assert_problem(&reply, StatusCode::SERVICE_UNAVAILABLE);
    assert!(!reply.body["detail"].as_str().unwrap().contains("refused"));
}

#[tokio::test]
async fn unknown_and_malformed_ids() {
    let harness = Harness::new();
    let unknown = send(
        harness.app(),
        get(&format!("/documents/{}", DocumentId::new())),
    )
    .await;
    assert_problem(&unknown, StatusCode::NOT_FOUND);

    let malformed = send(harness.app(), get("/documents/not-a-uuid")).await;
    assert_problem(&malformed, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn reads_fold_the_whole_stream() {
    let harness = Harness::new();
    let reply = send(harness.app(), upload_request("file", None, PNG)).await;
    let id: DocumentId = reply.body["id"].as_str().unwrap().parse().unwrap();
    let failure = DocumentEvent::ProcessingFailed {
        stage: Stage::Classification,
        reason: "model timed out".into(),
        retryable: true,
    };
    harness.events.append(id, 1, &[failure]).await.unwrap();

    let doc = send(harness.app(), get(&format!("/documents/{id}"))).await;
    assert_eq!(doc.body["status"], "failed");
    assert_eq!(doc.body["stage"], "classification");
    assert_eq!(doc.body["retryable"], true);
    assert_eq!(doc.body["version"], 2);
}

#[tokio::test]
async fn an_upload_starts_processing_for_its_document() {
    let harness = Harness::new();
    let reply = send(harness.app(), upload_request("file", None, PNG)).await;
    let id: DocumentId = reply.body["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(harness.started(), [(id, 1)]);
}

#[tokio::test]
async fn a_failed_start_is_recorded_and_reported_not_hidden() {
    let harness = Harness::new();
    let refusing = Arc::new(Starts {
        refuse: true,
        ..Starts::default()
    });
    let app = app_full(
        harness.events.clone(),
        harness.blobs.clone(),
        1024,
        refusing,
    );
    let reply = send(app, upload_request("file", None, PNG)).await;
    assert_problem(&reply, StatusCode::SERVICE_UNAVAILABLE);

    // The detail names the stored document, and its log says why it is stuck.
    let detail = reply.body["detail"].as_str().unwrap();
    let id = detail.split_whitespace().nth(1).unwrap();
    let doc = send(harness.app(), get(&format!("/documents/{id}"))).await;
    assert_eq!(doc.body["status"], "failed");
    assert_eq!(doc.body["stage"], "ingest");
    assert_eq!(doc.body["retryable"], true);
}

#[tokio::test]
async fn a_lost_reply_is_accepted_when_the_worker_has_already_started() {
    let harness = Harness::new();
    let app = app_full(
        harness.events.clone(),
        harness.blobs.clone(),
        1024,
        Arc::new(ReplyLost(harness.events.clone())),
    );
    // A 503 here would invite the client to upload the document again.
    let reply = send(app, upload_request("file", None, PNG)).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{:?}", reply.body);

    let id = reply.body["id"].as_str().unwrap();
    let doc = send(harness.app(), get(&format!("/documents/{id}"))).await;
    assert_eq!(doc.body["status"], "classified");
}

#[tokio::test]
async fn reviews_settle_fields_until_the_document_is_ready() {
    let harness = Harness::new();
    let id = harness.extracted().await;
    let before = send(harness.app(), get(&format!("/documents/{id}"))).await;
    assert_eq!(before.body["status"], "needs_review");
    assert_eq!(before.body["pending_fields"], serde_json::json!(["date"]));

    let corrected = serde_json::json!({
        "reviewer": "kenneth",
        "decision": "corrected",
        "value": {"type": "date", "value": "2026-12-18"},
        "expected_version": 4,
    });
    let reply = send(harness.app(), review(id, "date", &corrected)).await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
    assert_eq!(reply.body["status"], "ready");
    assert_eq!(reply.body["version"], 5);
    assert_eq!(
        reply.body["fields"]["date"]["review"]["value"]["value"],
        "2026-12-18"
    );

    let log = harness.events.load(id).await.unwrap();
    assert!(matches!(
        &log.last().unwrap().event,
        DocumentEvent::FieldReviewed { review: ReviewDecision::Corrected { .. }, reviewer, .. }
            if reviewer == "kenneth"
    ));
}

#[tokio::test]
async fn invalid_reviews_are_refused_with_the_reason() {
    let harness = Harness::new();
    let id = harness.extracted().await;
    let cases = [
        (
            "date",
            serde_json::json!({"reviewer": "k", "decision": "corrected", "value": {"type": "text", "value": "soon"}}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            "date",
            serde_json::json!({"reviewer": "k", "decision": "rejected", "reason": ""}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            "date",
            serde_json::json!({"reviewer": "", "decision": "confirmed"}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            "date",
            serde_json::json!({"reviewer": "k", "decision": "maybe"}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            "missing",
            serde_json::json!({"reviewer": "k", "decision": "confirmed"}),
            StatusCode::NOT_FOUND,
        ),
        (
            "date",
            serde_json::json!({"reviewer": "k", "decision": "confirmed", "expected_version": 2}),
            StatusCode::CONFLICT,
        ),
    ];
    for (field, body, status) in cases {
        let reply = send(harness.app(), review(id, field, &body)).await;
        assert_problem(&reply, status);
    }
    assert_eq!(harness.events.load(id).await.unwrap().len(), 4);
}

#[tokio::test]
async fn fields_cannot_be_reviewed_before_extraction_finishes() {
    let harness = Harness::new();
    let reply = send(harness.app(), upload_request("file", None, PNG)).await;
    let id: DocumentId = reply.body["id"].as_str().unwrap().parse().unwrap();
    let field = DocumentEvent::FieldExtracted {
        field: ExtractedField {
            name: "merchant".into(),
            value: FieldValue::Text("SPECIMEN".into()),
            raw_text: "SPECIMEN".into(),
            confidence: Confidence::new(0.5).unwrap(),
            evidence: vec![],
        },
        model: "fake".into(),
    };
    harness.events.append(id, 1, &[field]).await.unwrap();

    let body = serde_json::json!({"reviewer": "k", "decision": "confirmed"});
    let reply = send(harness.app(), review(id, "merchant", &body)).await;
    assert_problem(&reply, StatusCode::CONFLICT);
}

#[tokio::test]
async fn a_stuck_document_is_re_driven_as_a_run_of_its_own() {
    let harness = Harness::new();
    let id = harness.gave_up().await;
    let before = send(harness.app(), get(&format!("/documents/{id}"))).await;
    assert_eq!(before.body["stuck"], true);

    let reply = send(harness.app(), reprocess(id)).await;

    assert_eq!(reply.status, StatusCode::ACCEPTED, "{:?}", reply.body);
    assert_eq!(reply.body["status"], "received");
    assert_eq!(reply.body["stuck"], false);
    assert_eq!(reply.body["version"], 4);
    assert_eq!(harness.started(), [(id, 1), (id, 4)]);
    let requested = DocumentEvent::ReprocessingRequested {
        requested_by: "kenneth".into(),
    };
    assert_eq!(harness.events.load(id).await.unwrap()[3].event, requested);
}

#[tokio::test]
async fn re_driving_twice_starts_one_run() {
    let harness = Harness::new();

    // One after the other: the second finds the document processing again.
    let id = harness.gave_up().await;
    send(harness.app(), reprocess(id)).await;
    let second = send(harness.app(), reprocess(id)).await;
    assert_problem(&second, StatusCode::CONFLICT);
    assert_eq!(harness.started(), [(id, 1), (id, 4)]);

    // Both having read the same version: only one gets to append after it.
    let harness = Harness::new();
    let id = harness.gave_up().await;
    let both = Arc::new(ReadTogether {
        inner: harness.events.clone(),
        barrier: Barrier::new(2),
    });
    let app = app_full(both, harness.blobs.clone(), 1024, harness.starts.clone());
    let (one, two) = tokio::join!(send(app.clone(), reprocess(id)), send(app, reprocess(id)));
    let mut statuses = [one.status, two.status];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::ACCEPTED, StatusCode::CONFLICT]);
    assert_eq!(harness.started(), [(id, 1), (id, 4)]);
}

#[tokio::test]
async fn documents_that_are_not_stuck_are_left_alone() {
    let harness = Harness::new();
    let processing = harness.uploaded().await;
    let finished = harness.extracted().await;
    for (id, version) in [(processing, 1), (finished, 4)] {
        let reply = send(harness.app(), reprocess(id)).await;
        assert_problem(&reply, StatusCode::CONFLICT);
        assert_eq!(harness.events.load(id).await.unwrap().len(), version);
    }
    let unknown = send(harness.app(), reprocess(DocumentId::new())).await;
    assert_problem(&unknown, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_document_that_went_quiet_can_be_re_driven() {
    // The API died between recording the upload and starting it.
    let harness = Harness::new();
    let id = harness.uploaded().await;
    let app = app(AppState {
        stuck_after: TimeDelta::zero(),
        ..harness.state()
    });
    let doc = send(app.clone(), get(&format!("/documents/{id}"))).await;
    assert_eq!(doc.body["status"], "received");
    assert_eq!(doc.body["stuck"], true);

    let reply = send(app, reprocess(id)).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{:?}", reply.body);
}

#[tokio::test]
async fn a_re_drive_that_cannot_start_is_recorded_and_can_be_repeated() {
    let harness = Harness::new();
    let id = harness.gave_up().await;
    let refusing = Arc::new(Starts {
        refuse: true,
        ..Starts::default()
    });
    let app = app_full(
        harness.events.clone(),
        harness.blobs.clone(),
        1024,
        refusing,
    );
    let reply = send(app, reprocess(id)).await;
    assert_problem(&reply, StatusCode::SERVICE_UNAVAILABLE);
    let log = harness.events.load(id).await.unwrap();
    assert!(log[4].event.is_start_failure());

    let reply = send(harness.app(), reprocess(id)).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{:?}", reply.body);
    assert_eq!(harness.started(), [(id, 1), (id, 6)]);
}

#[tokio::test]
async fn a_name_postgres_cannot_store_is_refused() {
    let harness = Harness::new();
    let id = harness.gave_up().await;
    let request = Request::post(format!("/documents/{id}/reprocess"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"requested_by": "a\u0000b"}"#))
        .unwrap();
    let reply = send(harness.app(), request).await;
    assert_problem(&reply, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn a_request_is_traced_by_route_and_joins_the_callers_trace() {
    let capture = Capture::start();
    let harness = Harness::new();
    let id = harness.extracted().await;
    let mut request = get(&format!("/documents/{id}"));
    request.headers_mut().insert(
        "traceparent",
        "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"
            .parse()
            .unwrap(),
    );

    send(harness.app(), request).await;

    let span = capture.span("GET /documents/{id}");
    assert_eq!(attribute(&span, "document.id"), Some(id.to_string()));
    assert_eq!(integer(&span, "http.response.status_code"), Some(200));
    assert_eq!(span.parent_span_id.to_string(), "b7ad6b7169203331");
}

#[tokio::test]
async fn an_outage_is_traced_as_an_error() {
    let capture = Capture::start();
    let app = app_with(Arc::new(Down), Arc::new(Down), 1024);

    send(app, get(&format!("/documents/{}", DocumentId::new()))).await;

    let span = capture.span("GET /documents/{id}");
    assert_eq!(attribute(&span, "error.type").as_deref(), Some("503"));
}
