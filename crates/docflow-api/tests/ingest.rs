//! End-to-end ingest through the router, against real Postgres and MinIO.
//!
//! Ignored by default; CI runs it in the integration job.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use docflow_api::limits::Limits;
use docflow_api::processing::{Processing, StartError};
use docflow_api::{AppState, app};
use docflow_core::{Confidence, DocumentId};
use docflow_store::{PgEventStore, PgUploadKeys, S3BlobStore};
use serde_json::Value;
use tower::ServiceExt;

/// Accepts every start. Processing through Restate is covered by `workflow.rs`.
struct Accepting;

#[async_trait]
impl Processing for Accepting {
    async fn start(&self, _: DocumentId) -> Result<(), StartError> {
        Ok(())
    }
}

async fn state() -> AppState {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set for this test");
    let bucket = std::env::var("S3_BUCKET").expect("S3_BUCKET must be set for this test");
    let endpoint = std::env::var("S3_ENDPOINT").ok();

    let events = PgEventStore::connect(&url).await.unwrap();
    events.migrate().await.unwrap();
    let blobs = S3BlobStore::from_env(endpoint.as_deref(), bucket).await;
    blobs.create_bucket_if_missing().await.unwrap();

    AppState {
        upload_keys: Arc::new(PgUploadKeys::new(events.pool().clone())),
        limits: Limits::new(4, Duration::from_secs(30), Duration::from_secs(30)),
        events: Arc::new(events),
        blobs: Arc::new(blobs),
        processing: Arc::new(Accepting),
        max_upload_bytes: 1024 * 1024,
        auto_approve: Confidence::new(0.9).unwrap(),
    }
}

async fn json(response: axum::response::Response) -> Value {
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
#[ignore = "needs Postgres and MinIO"]
async fn upload_then_read_back_through_real_stores() {
    let app = app(state().await);

    let ready = app
        .clone()
        .oneshot(Request::get("/readyz").body(Body::empty()).unwrap());
    assert_eq!(ready.await.unwrap().status(), StatusCode::OK);

    // Distinct content per run, so the object isn't already in a reused bucket.
    let pdf = format!("%PDF-1.7\nSPECIMEN {}", docflow_core::DocumentId::new());
    let body = format!(
        "--b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"specimen.pdf\"\r\n\
         Content-Type: application/pdf\r\n\r\n{pdf}\r\n--b--\r\n"
    );
    let upload = || {
        Request::post("/documents")
            .header(header::CONTENT_TYPE, "multipart/form-data; boundary=b")
            .header("idempotency-key", "specimen-key".to_owned() + &pdf[18..])
            .body(Body::from(body.clone()))
            .unwrap()
    };
    let response = app.clone().oneshot(upload()).await.unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let location = response.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .to_owned();
    let accepted = json(response).await;

    // Sent again with the same key, it is the same document.
    let repeated = app.clone().oneshot(upload()).await.unwrap();
    assert_eq!(repeated.status(), StatusCode::ACCEPTED);
    assert_eq!(json(repeated).await["id"], accepted["id"]);

    let read = Request::get(&location).body(Body::empty()).unwrap();
    let response = app.oneshot(read).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let doc = json(response).await;
    assert_eq!(doc["id"], accepted["id"]);
    assert_eq!(doc["status"], "received");
    assert_eq!(doc["version"], 1);
    assert_eq!(doc["document"]["content_type"], "application/pdf");
    assert_eq!(doc["document"]["sha256"], accepted["sha256"]);
}
