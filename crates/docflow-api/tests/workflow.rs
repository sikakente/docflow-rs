//! End to end through a real Restate server: upload, durable processing in
//! the worker, review.
//!
//! The worker runs in this process with in-memory stores and a fake
//! extractor, so the only external dependency is Restate. Ignored by default;
//! CI runs it in the integration job. Locally, start `restate-server` (or
//! `make up`) and set `RESTATE_INGRESS_URL` and `RESTATE_ADMIN_URL`.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use chrono::NaiveDate;
use docflow_api::limits::Limits;
use docflow_api::processing::RestateIngress;
use docflow_api::{AppState, app};
use docflow_core::events::{DocumentEvent, Stage};
use docflow_core::{
    Confidence, DocumentId, DocumentKind, ExtractedField, FieldValue, ReconcileConfig,
};
use docflow_extract::{Extraction, FakeExtractor};
use docflow_store::{EventStore, InMemoryBlobStore, InMemoryEventStore, InMemoryUploadKeys};
use docflow_telemetry::testing::Capture;
use docflow_worker::{DocumentProcessor, Processor, RetryPolicy};
use restate_sdk::prelude::{Endpoint, HttpServer};
use serde_json::{Value, json};
use tower::ServiceExt;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nSPECIMEN receipt for the workflow test";
const PDF: &[u8] = b"%PDF-1.7\nSPECIMEN, which the extractor can't read";

fn env(key: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| panic!("{key} must be set for this test"))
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

/// Lines add up to 7.75 but the total reads 17.75, so `total` gets flagged.
fn misread_receipt() -> Extraction {
    let date = ExtractedField {
        name: "date".into(),
        value: FieldValue::Date(NaiveDate::from_ymd_opt(2026, 12, 19).unwrap()),
        raw_text: "19/12/2026".into(),
        confidence: Confidence::new(0.96).unwrap(),
        evidence: vec![],
    };
    Extraction {
        kind: DocumentKind::Receipt,
        confidence: Confidence::new(0.99).unwrap(),
        fields: vec![
            date,
            money("line_items[0].amount", 350),
            money("line_items[1].amount", 425),
            money("total", 1775),
        ],
        model: "fake".into(),
    }
}

/// Serves the worker on a free port and registers it with Restate.
async fn start_worker(events: Arc<InMemoryEventStore>, blobs: Arc<InMemoryBlobStore>) {
    let processor = Processor {
        events,
        blobs,
        // The first call fails, to exercise a recorded failure and a retry.
        extractor: Arc::new(FakeExtractor::new(misread_receipt()).failing(1)),
        reconcile: ReconcileConfig::new(Confidence::new(0.9).unwrap()),
        retry: RetryPolicy {
            max_attempts: 2,
            initial_backoff: Duration::from_millis(200),
            max_backoff: Duration::from_secs(1),
        },
    };
    let listener = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let endpoint = Endpoint::builder()
        .bind(DocumentProcessor::new(processor))
        .build();
    tokio::spawn(HttpServer::new(endpoint).serve(listener));

    let host = std::env::var("WORKER_HOST").unwrap_or_else(|_| "localhost".into());
    let response = reqwest::Client::new()
        .post(format!("{}/deployments", env("RESTATE_ADMIN_URL")))
        .json(&json!({"uri": format!("http://{host}:{port}"), "force": true}))
        .send()
        .await
        .unwrap();
    let status = response.status();
    assert!(
        status.is_success(),
        "{status}: {}",
        response.text().await.unwrap()
    );
}

async fn call(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

async fn upload(app: &Router, bytes: &[u8]) -> DocumentId {
    let boundary = "docflow-workflow-test";
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"specimen\"\r\n\r\n"
    )
    .into_bytes();
    body.extend(bytes);
    body.extend(format!("\r\n--{boundary}--\r\n").bytes());
    let request = Request::post("/documents")
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap();
    let (status, body) = call(app, request).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    body["id"].as_str().unwrap().parse().unwrap()
}

/// Polls until the document leaves the in-progress states.
async fn settled(app: &Router, id: DocumentId) -> Value {
    for _ in 0..100 {
        let request = Request::get(format!("/documents/{id}"))
            .body(Body::empty())
            .unwrap();
        let (_, body) = call(app, request).await;
        let done = match body["status"].as_str() {
            Some("needs_review" | "ready") => true,
            Some("failed") => body["retryable"] == false,
            _ => false,
        };
        if done {
            return body;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("document {id} did not settle");
}

#[tokio::test]
#[ignore = "needs a Restate server (RESTATE_INGRESS_URL, RESTATE_ADMIN_URL)"]
async fn upload_process_and_review_through_restate() {
    let capture = Capture::start();
    let events = Arc::new(InMemoryEventStore::default());
    let blobs = Arc::new(InMemoryBlobStore::default());
    start_worker(events.clone(), blobs.clone()).await;
    let app = app(AppState {
        events: events.clone(),
        blobs,
        processing: Arc::new(RestateIngress::new(&env("RESTATE_INGRESS_URL")).unwrap()),
        max_upload_bytes: 1024 * 1024,
        auto_approve: Confidence::new(0.9).unwrap(),
        upload_keys: Arc::new(InMemoryUploadKeys::default()),
        limits: Limits::new(4, Duration::from_secs(30), Duration::from_secs(30)),
    });

    // A receipt: one failed attempt, a retry, then a flag for review.
    let id = upload(&app, PNG).await;
    let doc = settled(&app, id).await;
    assert_eq!(doc["status"], "needs_review", "{doc}");
    assert_eq!(doc["pending_fields"], json!(["total"]));
    let log = events.load(id).await.unwrap();
    assert!(matches!(
        log[1].event,
        DocumentEvent::ProcessingFailed {
            stage: Stage::Extraction,
            retryable: true,
            ..
        }
    ));

    let review = json!({"reviewer": "kenneth", "decision": "confirmed"});
    let request = Request::post(format!("/documents/{id}/fields/total/review"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(review.to_string()))
        .unwrap();
    let (status, doc) = call(&app, request).await;
    assert_eq!(status, StatusCode::OK, "{doc}");
    assert_eq!(doc["status"], "ready");

    // A PDF can't be read as a page image: a terminal failure, visible in the status.
    let id = upload(&app, PDF).await;
    let doc = settled(&app, id).await;
    assert_eq!(doc["status"], "failed", "{doc}");
    assert_eq!(doc["stage"], "extraction");
    assert_eq!(doc["retryable"], false);

    // One trace per document, unbroken across Restate: request → start →
    // worker → step. The first document's spans finished long ago.
    let request = capture.span("POST /documents");
    let start = capture.span("start processing");
    let run = capture.span("process_document");
    let step = capture.span("extract");
    assert_eq!(start.parent_span_id, request.span_context.span_id());
    assert_eq!(run.parent_span_id, start.span_context.span_id());
    assert_eq!(step.parent_span_id, run.span_context.span_id());
    assert_eq!(
        step.span_context.trace_id(),
        request.span_context.trace_id()
    );
}
