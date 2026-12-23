//! The append-only event log. This is the source of truth for every document.

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::document::{Document, DocumentKind};
use crate::extraction::{Confidence, ExtractedField, FieldValue};
use crate::reconcile::Rule;

/// The pipeline stage an event or failure belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Ingest,
    Classification,
    Extraction,
    Reconciliation,
}

/// A reviewer's decision on one field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum ReviewDecision {
    Confirmed,
    Corrected { value: FieldValue },
    Rejected { reason: String },
}

/// Something that happened to a document. Events are never updated or deleted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum DocumentEvent {
    Uploaded {
        document: Document,
    },
    Classified {
        kind: DocumentKind,
        confidence: Confidence,
        model: String,
    },
    FieldExtracted {
        field: ExtractedField,
        model: String,
    },
    /// A reconciliation rule found a problem with a field. The field then
    /// needs review however confident the model was. Recorded instead of
    /// failing the document: the values are probably mostly right, and a
    /// person can settle the rest.
    FieldFlagged {
        field_name: String,
        rule: Rule,
        detail: String,
    },
    ExtractionCompleted,
    FieldReviewed {
        field_name: String,
        review: ReviewDecision,
        reviewer: String,
    },
    /// Failures are first-class events, never swallowed. A failed stage is
    /// visible in the log and in the derived status.
    ProcessingFailed {
        stage: Stage,
        reason: String,
        retryable: bool,
    },
}

/// An event with its position in the log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RecordedEvent {
    /// Position in this document's stream, starting at 1. Used for optimistic
    /// concurrency: appends must state the sequence they expect.
    pub sequence: u64,
    pub recorded_at: DateTime<Utc>,
    pub event: DocumentEvent,
}
