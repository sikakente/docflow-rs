//! Appends that are safe to repeat.
//!
//! A step can append its events and then crash before Restate records that
//! the step finished. On replay the step runs again with the same expected
//! sequence and the same events. The store rejects the second append as a
//! conflict, and this module recognises the conflict as our own earlier write
//! rather than a competing one.
//!
//! One other writer is expected: the API, when it can't tell whether Restate
//! accepted a document. Its event is stepped over, not treated as a competitor.

use docflow_core::DocumentId;
use docflow_core::events::DocumentEvent;
use docflow_store::{EventStore, EventStoreError};

use crate::journal::StepError;

/// How often to append again after stepping past a start failure. The API
/// records at most one per start, so a second conflict is already unusual.
const MAX_APPENDS: u32 = 3;

/// Appends `events` after `expected` and returns the new last sequence.
///
/// If the stream has moved on, what was written after `expected` decides:
///
/// - The same `events`: an earlier run of this step wrote them, so this
///   succeeds without writing.
/// - Only failures to start: the API gave up waiting for Restate, which had
///   accepted the document all the same. This workflow running proves the
///   claim wrong, so `events` go after it, and the first success clears it.
/// - Anything else is a competing writer and a terminal error: the workflow's
///   view of the document is no longer true.
pub async fn append_once(
    store: &dyn EventStore,
    document_id: DocumentId,
    expected: u64,
    events: &[DocumentEvent],
) -> Result<u64, StepError> {
    let mut after = expected;
    for _ in 0..MAX_APPENDS {
        let actual = match store.append(document_id, after, events).await {
            Ok(_) => return Ok(after + events.len() as u64),
            Err(EventStoreError::Conflict { actual, .. }) => actual,
            Err(error) => return Err(store_error(&error)),
        };
        let stream = store
            .load(document_id)
            .await
            .map_err(|error| store_error(&error))?;
        let start = usize::try_from(expected).unwrap_or(usize::MAX);
        let written = stream.get(start..).unwrap_or_default();
        let start_failures = written
            .iter()
            .take_while(|recorded| recorded.event.is_start_failure())
            .count();
        let rest = &written[start_failures..];
        after = expected + start_failures as u64;

        let ours = rest
            .get(..events.len())
            .is_some_and(|rest| rest.iter().map(|recorded| &recorded.event).eq(events));
        if ours {
            tracing::info!(%document_id, expected, "events already appended by an earlier attempt");
            return Ok(after + events.len() as u64);
        }
        if start_failures == 0 || !rest.is_empty() {
            return Err(StepError::Terminal(format!(
                "document {document_id} changed while processing: expected sequence \
                 {expected}, found {actual} with different events"
            )));
        }
        tracing::warn!(%document_id, expected, "the start was reported as failed, but it worked; carrying on");
    }
    Err(StepError::Transient(format!(
        "document {document_id} kept changing while appending after sequence {expected}"
    )))
}

/// Backend outages are worth retrying; a corrupt stream is not.
pub(crate) fn store_error(error: &EventStoreError) -> StepError {
    match error {
        EventStoreError::Backend(_) => StepError::Transient(error.to_string()),
        EventStoreError::Conflict { .. } | EventStoreError::Corrupt { .. } => {
            StepError::Terminal(error.to_string())
        }
    }
}
