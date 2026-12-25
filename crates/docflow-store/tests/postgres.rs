//! Integration tests against a real Postgres.
//!
//! Ignored by default because they need a database. CI runs them with a
//! Postgres service container: `cargo test -- --ignored`, with `DATABASE_URL`
//! set. Each test uses fresh document ids, so tests share one database safely.

use chrono::Utc;
use docflow_core::events::{DocumentEvent, ReviewDecision, Stage};
use docflow_core::{Document, DocumentId, FieldValue};
use docflow_store::{EventStore, EventStoreError, PgEventStore};

async fn store() -> PgEventStore {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set for this test");
    let store = PgEventStore::connect(&url).await.unwrap();
    store.migrate().await.unwrap();
    store
}

fn uploaded(id: DocumentId) -> DocumentEvent {
    DocumentEvent::Uploaded {
        document: Document {
            id,
            filename: "specimen-receipt.png".into(),
            content_type: "image/png".into(),
            sha256: "ab".repeat(32),
            size_bytes: 1024,
            uploaded_at: Utc::now(),
        },
    }
}

fn failed() -> DocumentEvent {
    DocumentEvent::ProcessingFailed {
        stage: Stage::Classification,
        reason: "model timed out".into(),
        retryable: true,
    }
}

#[tokio::test]
#[ignore = "needs Postgres (DATABASE_URL)"]
async fn appended_events_load_back_in_order() {
    let store = store().await;
    let id = DocumentId::new();

    let first = store.append(id, 0, &[uploaded(id)]).await.unwrap();
    let rest = store
        .append(id, 1, &[failed(), DocumentEvent::ExtractionCompleted])
        .await
        .unwrap();
    assert_eq!(first[0].sequence, 1);
    assert_eq!(rest.iter().map(|e| e.sequence).collect::<Vec<_>>(), [2, 3]);

    let loaded = store.load(id).await.unwrap();
    assert_eq!(loaded.len(), 3);
    assert_eq!(loaded[0].event, first[0].event);
    assert_eq!(loaded[1].event, failed());
    assert_eq!(loaded[2].event, DocumentEvent::ExtractionCompleted);
}

#[tokio::test]
#[ignore = "needs Postgres (DATABASE_URL)"]
async fn unknown_streams_load_empty() {
    let store = store().await;
    let events = store.load(DocumentId::new()).await.unwrap();
    assert_eq!(events.len(), 0);
}

#[tokio::test]
#[ignore = "needs Postgres (DATABASE_URL)"]
async fn stale_appends_are_rejected_and_write_nothing() {
    let store = store().await;
    let id = DocumentId::new();
    store
        .append(id, 0, &[uploaded(id), failed()])
        .await
        .unwrap();

    let err = store.append(id, 1, &[failed()]).await.unwrap_err();
    assert!(
        matches!(
            err,
            EventStoreError::Conflict {
                expected: 1,
                actual: 2,
                ..
            }
        ),
        "{err:?}"
    );
    assert_eq!(store.load(id).await.unwrap().len(), 2);
}

#[tokio::test]
#[ignore = "needs Postgres (DATABASE_URL)"]
async fn concurrent_writers_cannot_both_append() {
    let store = store().await;
    let id = DocumentId::new();
    store.append(id, 0, &[uploaded(id)]).await.unwrap();

    // Both writers read sequence 1 and race for sequence 2. The unique
    // constraint lets exactly one through, however the race interleaves.
    let (first, second) = ([failed()], [DocumentEvent::ExtractionCompleted]);
    let (a, b) = tokio::join!(store.append(id, 1, &first), store.append(id, 1, &second));
    let conflicts = [&a, &b]
        .iter()
        .filter(|r| matches!(r, Err(EventStoreError::Conflict { .. })))
        .count();
    assert_eq!(conflicts, 1, "a: {a:?}, b: {b:?}");
    assert_eq!(store.load(id).await.unwrap().len(), 2);
}

#[tokio::test]
#[ignore = "needs Postgres (DATABASE_URL)"]
async fn the_database_refuses_to_rewrite_history() {
    let store = store().await;
    let id = DocumentId::new();
    store.append(id, 0, &[uploaded(id)]).await.unwrap();

    for statement in [
        "UPDATE events SET event_type = 'tampered' WHERE document_id = $1",
        "DELETE FROM events WHERE document_id = $1",
    ] {
        let result = sqlx::query(statement)
            .bind(id.as_uuid())
            .execute(store.pool())
            .await;
        assert!(result.is_err(), "{statement} should fail");
    }
    assert_eq!(store.load(id).await.unwrap().len(), 1);
}

#[tokio::test]
#[ignore = "needs Postgres (DATABASE_URL)"]
async fn ping_succeeds_against_a_live_database() {
    store().await.ping().await.unwrap();
}

#[tokio::test]
#[ignore = "needs Postgres (DATABASE_URL)"]
async fn only_reviewed_documents_are_listed_and_only_once() {
    let store = store().await;
    let (reviewed, untouched) = (DocumentId::new(), DocumentId::new());
    let review = DocumentEvent::FieldReviewed {
        field_name: "total".into(),
        review: ReviewDecision::Confirmed,
        reviewer: "specimen".into(),
    };
    let log = [uploaded(reviewed), review.clone(), review];
    store.append(reviewed, 0, &log).await.unwrap();
    store
        .append(untouched, 0, &[uploaded(untouched)])
        .await
        .unwrap();

    // The database is shared with other tests, so look only for these two.
    let ids = store.reviewed_documents().await.unwrap();
    assert_eq!(ids.iter().filter(|id| **id == reviewed).count(), 1);
    assert!(!ids.contains(&untouched));
}

/// Postgres refuses NUL in `jsonb`, and JSON has no infinity: it would be
/// stored as `null` and never load again. Neither may look like an outage,
/// because retrying an outage is right and retrying these is not.
#[tokio::test]
#[ignore = "needs Postgres (DATABASE_URL)"]
async fn events_that_could_not_be_read_back_are_refused() {
    let store = store().await;
    let id = DocumentId::new();
    store.append(id, 0, &[uploaded(id)]).await.unwrap();

    for value in [
        FieldValue::Text("a\0b".into()),
        FieldValue::Number(f64::INFINITY),
    ] {
        let review = DocumentEvent::FieldReviewed {
            field_name: "total".into(),
            review: ReviewDecision::Corrected { value },
            reviewer: "specimen".into(),
        };
        let error = store.append(id, 1, &[review]).await.unwrap_err();
        assert!(
            matches!(error, EventStoreError::Unstorable { .. }),
            "{error:?}"
        );
    }
    assert_eq!(store.load(id).await.unwrap().len(), 1);
}
