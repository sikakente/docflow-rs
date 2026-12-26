//! Shared handler state.

use std::sync::Arc;

use docflow_core::Confidence;
use docflow_store::{BlobStore, EventStore, UploadKeys};

use crate::limits::Limits;
use crate::processing::Processing;

/// What handlers need. Stores are trait objects so tests swap in in-memory
/// fakes and production uses Postgres and S3, with no generics leaking into
/// every handler signature.
#[derive(Clone)]
pub struct AppState {
    pub events: Arc<dyn EventStore>,
    pub blobs: Arc<dyn BlobStore>,
    pub upload_keys: Arc<dyn UploadKeys>,
    pub processing: Arc<dyn Processing>,
    pub max_upload_bytes: usize,
    pub auto_approve: Confidence,
    pub limits: Limits,
}
