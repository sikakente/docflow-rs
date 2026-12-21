//! Storage for docflow.
//!
//! Two stores, each behind a trait so the API can be tested with in-memory
//! fakes and run against Postgres and S3 (or MinIO) in production:
//!
//! - [`EventStore`]: the append-only document event log, with optimistic
//!   concurrency on `(document_id, sequence)`. See ADR 0002 and ADR 0005.
//! - [`BlobStore`]: uploaded files, keyed by the SHA-256 of their bytes so a
//!   file uploaded twice is stored once.
//!
//! This crate does I/O so that `docflow-core` doesn't have to.

pub mod blob;
pub mod event_store;
pub mod memory;
pub mod postgres;
pub mod s3;

pub use blob::{BlobStore, BlobStoreError, ContentHash, PutOutcome};
pub use event_store::{EventStore, EventStoreError};
pub use memory::{InMemoryBlobStore, InMemoryEventStore};
pub use postgres::PgEventStore;
pub use s3::S3BlobStore;

/// Errors from a backend (database driver, HTTP client) that callers don't
/// match on. Kept boxed so the traits don't leak `sqlx` or AWS types.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
