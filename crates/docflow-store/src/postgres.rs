//! Postgres-backed event store.
//!
//! Queries are checked at runtime rather than with `sqlx::query!`, so the
//! workspace builds without a database or an offline query cache. The
//! integration tests in `tests/postgres.rs` cover every query instead.

use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use docflow_core::DocumentId;
use docflow_core::events::{DocumentEvent, RecordedEvent};
use sqlx::postgres::PgPoolOptions;
use sqlx::types::Json;
use sqlx::{PgPool, Row};

use crate::event_store::{EventStore, EventStoreError, check_storable, event_type};

/// Name of the unique constraint in the migration. A violation of it means a
/// concurrent writer won the race for the same sequence number.
const SEQUENCE_CONSTRAINT: &str = "events_document_sequence_key";

#[derive(Debug, Clone)]
pub struct PgEventStore {
    pool: PgPool,
}

impl PgEventStore {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Connects with a short acquire timeout, so a database outage fails
    /// requests and readiness checks quickly instead of hanging them.
    pub async fn connect(database_url: &str) -> Result<Self, EventStoreError> {
        let pool = PgPoolOptions::new()
            .max_connections(10)
            .acquire_timeout(Duration::from_secs(3))
            .connect(database_url)
            .await
            .map_err(backend)?;
        Ok(Self::new(pool))
    }

    /// Applies pending migrations. Safe to call from several processes at once:
    /// sqlx takes an advisory lock while migrating.
    pub async fn migrate(&self) -> Result<(), EventStoreError> {
        sqlx::migrate!()
            .run(&self.pool)
            .await
            .map_err(|err| EventStoreError::Backend(err.into()))
    }

    #[must_use]
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Every document a person has reviewed, oldest first. Scans the log, so
    /// it is for offline jobs such as exporting corrections, not requests.
    pub async fn reviewed_documents(&self) -> Result<Vec<DocumentId>, EventStoreError> {
        let ids: Vec<uuid::Uuid> = sqlx::query_scalar(
            "SELECT DISTINCT document_id FROM events \
             WHERE event_type = 'field_reviewed' ORDER BY document_id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        Ok(ids.into_iter().map(DocumentId::from_uuid).collect())
    }

    async fn current_sequence(
        executor: impl sqlx::PgExecutor<'_>,
        document_id: DocumentId,
    ) -> Result<u64, EventStoreError> {
        let sequence: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE document_id = $1",
        )
        .bind(document_id.as_uuid())
        .fetch_one(executor)
        .await
        .map_err(backend)?;
        Ok(u64::try_from(sequence).unwrap_or_default())
    }
}

#[async_trait]
impl EventStore for PgEventStore {
    async fn append(
        &self,
        document_id: DocumentId,
        expected_sequence: u64,
        events: &[DocumentEvent],
    ) -> Result<Vec<RecordedEvent>, EventStoreError> {
        check_storable(events)?;
        let mut tx = self.pool.begin().await.map_err(backend)?;

        // Fail fast with an accurate `actual` in the common case. The unique
        // constraint below still catches writers that race past this check.
        let actual = Self::current_sequence(&mut *tx, document_id).await?;
        if actual != expected_sequence {
            return Err(EventStoreError::Conflict {
                document_id,
                expected: expected_sequence,
                actual,
            });
        }

        let mut recorded = Vec::with_capacity(events.len());
        for (sequence, event) in (expected_sequence + 1..).zip(events) {
            let result = sqlx::query_scalar::<_, DateTime<Utc>>(
                "INSERT INTO events (document_id, sequence, event_type, payload) \
                 VALUES ($1, $2, $3, $4) RETURNING recorded_at",
            )
            .bind(document_id.as_uuid())
            .bind(to_db_sequence(sequence)?)
            .bind(event_type(event))
            .bind(Json(event))
            .fetch_one(&mut *tx)
            .await;

            match result {
                Ok(recorded_at) => recorded.push(RecordedEvent {
                    sequence,
                    recorded_at,
                    event: event.clone(),
                }),
                Err(err) if violates_sequence_constraint(&err) => {
                    drop(tx);
                    return Err(EventStoreError::Conflict {
                        document_id,
                        expected: expected_sequence,
                        actual: Self::current_sequence(&self.pool, document_id).await?,
                    });
                }
                Err(err) => return Err(backend(err)),
            }
        }

        tx.commit().await.map_err(backend)?;
        Ok(recorded)
    }

    async fn load(&self, document_id: DocumentId) -> Result<Vec<RecordedEvent>, EventStoreError> {
        let rows = sqlx::query(
            "SELECT sequence, recorded_at, payload FROM events \
             WHERE document_id = $1 ORDER BY sequence",
        )
        .bind(document_id.as_uuid())
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;

        let mut events = Vec::with_capacity(rows.len());
        for (expected, row) in (1_u64..).zip(rows) {
            let corrupt = |reason: String| EventStoreError::Corrupt {
                document_id,
                sequence: expected,
                reason,
            };
            let sequence: i64 = row.try_get("sequence").map_err(backend)?;
            if u64::try_from(sequence).ok() != Some(expected) {
                return Err(corrupt(format!("found sequence {sequence} in its place")));
            }
            let Json(payload): Json<serde_json::Value> = row.try_get("payload").map_err(backend)?;
            let event = serde_json::from_value(payload).map_err(|err| corrupt(err.to_string()))?;
            events.push(RecordedEvent {
                sequence: expected,
                recorded_at: row.try_get("recorded_at").map_err(backend)?,
                event,
            });
        }
        Ok(events)
    }

    async fn ping(&self) -> Result<(), EventStoreError> {
        sqlx::query("SELECT 1")
            .execute(&self.pool)
            .await
            .map(drop)
            .map_err(backend)
    }
}

fn backend(err: sqlx::Error) -> EventStoreError {
    EventStoreError::Backend(err.into())
}

fn to_db_sequence(sequence: u64) -> Result<i64, EventStoreError> {
    i64::try_from(sequence)
        .map_err(|_| EventStoreError::Backend(format!("sequence {sequence} overflows").into()))
}

fn violates_sequence_constraint(err: &sqlx::Error) -> bool {
    err.as_database_error()
        .and_then(sqlx::error::DatabaseError::constraint)
        == Some(SEQUENCE_CONSTRAINT)
}
