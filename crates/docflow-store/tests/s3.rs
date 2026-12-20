//! Integration tests against real S3-compatible storage (MinIO in CI).
//!
//! Ignored by default. CI runs them with MinIO and sets `S3_ENDPOINT`,
//! `S3_BUCKET` and the standard `AWS_*` credentials.

use bytes::Bytes;
use docflow_store::{BlobStore, ContentHash, PutOutcome, S3BlobStore};

async fn store(bucket: &str) -> S3BlobStore {
    let endpoint = std::env::var("S3_ENDPOINT").ok();
    S3BlobStore::from_env(endpoint.as_deref(), bucket).await
}

fn bucket() -> String {
    std::env::var("S3_BUCKET").expect("S3_BUCKET must be set for this test")
}

#[tokio::test]
#[ignore = "needs S3 or MinIO (S3_ENDPOINT, S3_BUCKET)"]
async fn identical_uploads_are_stored_once() {
    let store = store(&bucket()).await;
    store.create_bucket_if_missing().await.unwrap();

    // Unique per run, so a reused bucket doesn't turn `Created` into a dedup hit.
    let bytes = Bytes::from(format!("SPECIMEN {}", uuid::Uuid::now_v7()));
    let hash = ContentHash::of(&bytes);

    let first = store.put(hash, bytes.clone(), "application/pdf").await;
    let second = store.put(hash, bytes.clone(), "application/pdf").await;
    assert_eq!(first.unwrap(), PutOutcome::Created);
    assert_eq!(second.unwrap(), PutOutcome::AlreadyExists);

    let object = store
        .client()
        .get_object()
        .bucket(store.bucket())
        .key(hash.object_key())
        .send()
        .await
        .unwrap();
    assert_eq!(object.content_type(), Some("application/pdf"));
    let stored = object.body.collect().await.unwrap().into_bytes();
    assert_eq!(stored, bytes);
    assert_eq!(store.get(hash).await.unwrap(), Some(bytes));
}

#[tokio::test]
#[ignore = "needs S3 or MinIO (S3_ENDPOINT, S3_BUCKET)"]
async fn get_returns_none_for_a_missing_object() {
    let store = store(&bucket()).await;
    store.create_bucket_if_missing().await.unwrap();
    let hash = ContentHash::of(format!("never stored {}", uuid::Uuid::now_v7()).as_bytes());
    assert_eq!(store.get(hash).await.unwrap(), None);
}

#[tokio::test]
#[ignore = "needs S3 or MinIO (S3_ENDPOINT, S3_BUCKET)"]
async fn ping_fails_when_the_bucket_is_missing() {
    let missing = format!("docflow-missing-{}", uuid::Uuid::now_v7().simple());
    assert!(store(&missing).await.ping().await.is_err());

    let present = store(&bucket()).await;
    present.create_bucket_if_missing().await.unwrap();
    present.ping().await.unwrap();
}
