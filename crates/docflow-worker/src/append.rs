//! Appends that are safe to repeat.
//!
//! A step can append its events and then crash before Restate records that
//! the step finished. On replay the step runs again with the same expected
//! sequence and the same events. The store rejects the second append as a
//! conflict, and this module recognises the conflict as our own earlier write
//! rather than a competing one.

use docflow_core::DocumentId;
use docflow_core::events::DocumentEvent;
use docflow_store::{EventStore, EventStoreError};

use crate::journal::StepError;

/// Appends `events` after `expected` and returns the new last sequence.
///
/// If the stream has moved on and the events after `expected` are exactly
/// `events`, an earlier run of the same step wrote them, so this succeeds
/// without writing. Anything else at that position is a competing writer and
/// a terminal error: the workflow's view of the document is no longer true.
pub async fn append_once(
    store: &dyn EventStore,
    document_id: DocumentId,
    expected: u64,
    events: &[DocumentEvent],
) -> Result<u64, StepError> {
    let last = expected + events.len() as u64;
    match store.append(document_id, expected, events).await {
        Ok(_) => Ok(last),
        Err(EventStoreError::Conflict { actual, .. }) => {
            let stream = store
                .load(document_id)
                .await
                .map_err(|error| store_error(&error))?;
            let start = usize::try_from(expected).unwrap_or(usize::MAX);
            let written: Vec<&DocumentEvent> = stream
                .iter()
                .skip(start)
                .take(events.len())
                .map(|recorded| &recorded.event)
                .collect();
            if written.len() == events.len() && written.iter().copied().eq(events.iter()) {
                tracing::info!(%document_id, expected, "events already appended by an earlier attempt");
                Ok(last)
            } else {
                Err(StepError::Terminal(format!(
                    "document {document_id} changed while processing: expected sequence \
                     {expected}, found {actual} with different events"
                )))
            }
        }
        Err(error) => Err(store_error(&error)),
    }
}

/// Backend outages are worth retrying; a corrupt stream or an event that can't
/// be stored is not.
pub(crate) fn store_error(error: &EventStoreError) -> StepError {
    match error {
        EventStoreError::Backend(_) => StepError::Transient(error.to_string()),
        EventStoreError::Conflict { .. }
        | EventStoreError::Corrupt { .. }
        | EventStoreError::Unstorable { .. } => StepError::Terminal(error.to_string()),
    }
}
