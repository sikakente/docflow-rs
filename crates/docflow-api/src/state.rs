//! Shared handler state.

use std::sync::Arc;

use chrono::TimeDelta;
use docflow_core::Confidence;
use docflow_store::{BlobStore, EventStore};

use crate::processing::Processing;

/// What handlers need. Stores are trait objects so tests swap in in-memory
/// fakes and production uses Postgres and S3, with no generics leaking into
/// every handler signature.
#[derive(Clone)]
pub struct AppState {
    pub events: Arc<dyn EventStore>,
    pub blobs: Arc<dyn BlobStore>,
    pub processing: Arc<dyn Processing>,
    pub max_upload_bytes: usize,
    pub auto_approve: Confidence,
    /// How long a document may go without an event before it counts as stuck.
    pub stuck_after: TimeDelta,
}
