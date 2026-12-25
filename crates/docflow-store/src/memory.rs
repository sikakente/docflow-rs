//! In-memory stores for tests. They follow the same contract as the real
//! stores (same conflict rule, same dedup rule), so handler tests exercise
//! real behaviour without Docker.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use async_trait::async_trait;
use bytes::Bytes;
use chrono::Utc;
use docflow_core::DocumentId;
use docflow_core::events::{DocumentEvent, RecordedEvent};

use crate::blob::{BlobStore, BlobStoreError, ContentHash, PutOutcome};
use crate::event_store::{EventStore, EventStoreError, check_storable};

#[derive(Debug, Default)]
pub struct InMemoryEventStore {
    streams: Mutex<HashMap<DocumentId, Vec<RecordedEvent>>>,
}

#[async_trait]
impl EventStore for InMemoryEventStore {
    async fn append(
        &self,
        document_id: DocumentId,
        expected_sequence: u64,
        events: &[DocumentEvent],
    ) -> Result<Vec<RecordedEvent>, EventStoreError> {
        check_storable(events)?;
        let mut streams = self.streams.lock().unwrap_or_else(PoisonError::into_inner);
        let stream = streams.entry(document_id).or_default();
        let actual = stream.len() as u64;
        if actual != expected_sequence {
            return Err(EventStoreError::Conflict {
                document_id,
                expected: expected_sequence,
                actual,
            });
        }
        let recorded_at = Utc::now();
        let recorded: Vec<RecordedEvent> = (expected_sequence + 1..)
            .zip(events)
            .map(|(sequence, event)| RecordedEvent {
                sequence,
                recorded_at,
                event: event.clone(),
            })
            .collect();
        stream.extend(recorded.iter().cloned());
        Ok(recorded)
    }

    async fn load(&self, document_id: DocumentId) -> Result<Vec<RecordedEvent>, EventStoreError> {
        let streams = self.streams.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(streams.get(&document_id).cloned().unwrap_or_default())
    }

    async fn ping(&self) -> Result<(), EventStoreError> {
        Ok(())
    }
}

#[derive(Debug, Default)]
pub struct InMemoryBlobStore {
    objects: Mutex<HashMap<String, (Bytes, String)>>,
}

impl InMemoryBlobStore {
    /// Number of distinct objects stored, so tests can check dedup.
    #[must_use]
    pub fn len(&self) -> usize {
        self.objects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The stored bytes and content type for `hash`, if any.
    #[must_use]
    pub fn get(&self, hash: ContentHash) -> Option<(Bytes, String)> {
        self.objects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&hash.object_key())
            .cloned()
    }
}

#[async_trait]
impl BlobStore for InMemoryBlobStore {
    async fn put(
        &self,
        hash: ContentHash,
        bytes: Bytes,
        content_type: &str,
    ) -> Result<PutOutcome, BlobStoreError> {
        let mut objects = self.objects.lock().unwrap_or_else(PoisonError::into_inner);
        let key = hash.object_key();
        if objects.contains_key(&key) {
            return Ok(PutOutcome::AlreadyExists);
        }
        objects.insert(key, (bytes, content_type.to_owned()));
        Ok(PutOutcome::Created)
    }

    async fn get(&self, hash: ContentHash) -> Result<Option<Bytes>, BlobStoreError> {
        Ok(InMemoryBlobStore::get(self, hash).map(|(bytes, _)| bytes))
    }

    async fn ping(&self) -> Result<(), BlobStoreError> {
        Ok(())
    }
}
