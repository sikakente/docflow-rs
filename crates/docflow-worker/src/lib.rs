//! Durable document processing for docflow (ADR 0003).
//!
//! A [Restate](https://restate.dev) service with one handler,
//! `DocumentProcessor/process_document`. The API starts it after appending
//! `Uploaded`. For each document it:
//!
//! 1. loads the event stream,
//! 2. reads the stored page and calls the [`docflow_extract::Extractor`],
//! 3. appends `Classified` and one `FieldExtracted` per field,
//! 4. runs the reconciliation rules from [`docflow_core::reconcile`],
//! 5. appends any `FieldFlagged` events and `ExtractionCompleted`.
//!
//! Every step is journaled, and every append states the sequence it expects,
//! so a replay never writes twice ([`append`]). A failed attempt appends
//! `ProcessingFailed`; retryable failures are tried again after a durable
//! sleep, and the last failure is marked not retryable so the status shows
//! the document is stuck. The invocation then fails too: it never reports
//! success after a failure. A person can re-drive a stuck document, which
//! starts a new invocation and stops any earlier one from writing (ADR 0008).

pub mod append;
pub mod config;
pub mod journal;
pub mod process;
pub mod service;

pub use journal::{Journal, StepError};
pub use process::{Processor, RetryPolicy, Summary, process};
pub use service::{DocumentProcessor, SERVICE_NAME};

#[cfg(test)]
mod tests;
