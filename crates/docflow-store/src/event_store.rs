//! The event store contract.

use async_trait::async_trait;
use docflow_core::DocumentId;
use docflow_core::events::{DocumentEvent, RecordedEvent};
use serde_json::Value;
use thiserror::Error;

use crate::BoxError;

#[derive(Debug, Error)]
pub enum EventStoreError {
    /// Someone else appended to the stream since the caller last read it. The
    /// caller should reload, re-decide and retry, not blindly re-append.
    #[error("stream {document_id} is at sequence {actual}, but the append expected {expected}")]
    Conflict {
        document_id: DocumentId,
        expected: u64,
        actual: u64,
    },
    /// A stored event could not be decoded. This is never skipped: a stream
    /// with a hole in it would fold to a wrong state.
    #[error("event {sequence} of stream {document_id} is unreadable: {reason}")]
    Corrupt {
        document_id: DocumentId,
        sequence: u64,
        reason: String,
    },
    /// The event would not survive being stored, so nothing was written.
    /// Trying again can't help.
    #[error("the event can't be stored: {reason}")]
    Unstorable { reason: String },
    #[error("event store unavailable: {0}")]
    Backend(#[source] BoxError),
}

/// An append-only log of events per document.
#[async_trait]
pub trait EventStore: Send + Sync {
    /// Appends `events` to the stream of `document_id`.
    ///
    /// `expected_sequence` is the sequence of the last event the caller has
    /// seen (`0` for a new stream). The first new event gets
    /// `expected_sequence + 1`. If the stream has moved on, nothing is written
    /// and [`EventStoreError::Conflict`] is returned. Appends are atomic: all
    /// events are written or none are. An event that could not be read back is
    /// refused with [`EventStoreError::Unstorable`], because the log can't be
    /// repaired once it is in.
    async fn append(
        &self,
        document_id: DocumentId,
        expected_sequence: u64,
        events: &[DocumentEvent],
    ) -> Result<Vec<RecordedEvent>, EventStoreError>;

    /// Loads the whole stream in sequence order. An unknown document gives an
    /// empty vector rather than an error, so callers decide what "missing" means.
    async fn load(&self, document_id: DocumentId) -> Result<Vec<RecordedEvent>, EventStoreError>;

    /// Checks the store is reachable, for readiness probes.
    async fn ping(&self) -> Result<(), EventStoreError>;
}

/// Refuses events that could not be stored and read back: Postgres rejects NUL
/// characters in `jsonb`, and a number that isn't finite becomes `null`.
pub(crate) fn check_storable(events: &[DocumentEvent]) -> Result<(), EventStoreError> {
    let unstorable = |reason: String| EventStoreError::Unstorable { reason };
    for event in events {
        let payload = serde_json::to_value(event).map_err(|error| unstorable(error.to_string()))?;
        if contains_nul(&payload) {
            return Err(unstorable("text contains a NUL character".into()));
        }
        serde_json::from_value::<DocumentEvent>(payload)
            .map_err(|error| unstorable(format!("it would not read back: {error}")))?;
    }
    Ok(())
}

fn contains_nul(value: &Value) -> bool {
    match value {
        Value::String(text) => text.contains('\0'),
        Value::Array(items) => items.iter().any(contains_nul),
        Value::Object(fields) => fields.values().any(contains_nul),
        Value::Null | Value::Bool(_) | Value::Number(_) => false,
    }
}

/// The `event` tag serde writes for a variant, stored in its own column so
/// the log can be queried by type without parsing payloads.
pub(crate) fn event_type(event: &DocumentEvent) -> &'static str {
    match event {
        DocumentEvent::Uploaded { .. } => "uploaded",
        DocumentEvent::Classified { .. } => "classified",
        DocumentEvent::FieldExtracted { .. } => "field_extracted",
        DocumentEvent::FieldFlagged { .. } => "field_flagged",
        DocumentEvent::ExtractionCompleted => "extraction_completed",
        DocumentEvent::FieldReviewed { .. } => "field_reviewed",
        DocumentEvent::ProcessingFailed { .. } => "processing_failed",
    }
}

#[cfg(test)]
mod tests {
    use docflow_core::events::Stage;

    use super::*;

    #[test]
    fn event_type_matches_the_serde_tag() {
        let events = [
            DocumentEvent::ExtractionCompleted,
            DocumentEvent::ProcessingFailed {
                stage: Stage::Ingest,
                reason: "test".into(),
                retryable: false,
            },
        ];
        for event in &events {
            let json = serde_json::to_value(event).unwrap();
            assert_eq!(json["event"], event_type(event));
        }
    }
}
