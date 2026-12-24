//! The event store contract.

use async_trait::async_trait;
use docflow_core::DocumentId;
use docflow_core::events::{DocumentEvent, RecordedEvent};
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
    /// events are written or none are.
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
        DocumentEvent::ReprocessingRequested { .. } => "reprocessing_requested",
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
            DocumentEvent::ReprocessingRequested {
                requested_by: "test".into(),
            },
        ];
        for event in &events {
            let json = serde_json::to_value(event).unwrap();
            assert_eq!(json["event"], event_type(event));
        }
    }
}
