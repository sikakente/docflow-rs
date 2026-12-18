//! Uploaded documents and the kinds we know how to process.

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::DocumentId;

/// The kinds of document the pipeline can classify.
///
/// These map onto public datasets so results can be published:
/// receipts (CORD), scanned forms (FUNSD) and invoices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DocumentKind {
    Receipt,
    Invoice,
    Form,
    Letter,
    /// The model could not place the page in a known kind.
    Unknown,
}

impl DocumentKind {
    /// Whether this kind has an extraction schema. `Unknown` goes straight to review.
    #[must_use]
    pub const fn is_extractable(self) -> bool {
        !matches!(self, Self::Unknown)
    }
}

/// Metadata for an uploaded file. The bytes live in object storage, keyed by `sha256`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Document {
    pub id: DocumentId,
    pub filename: String,
    pub content_type: String,
    /// Hex-encoded SHA-256 of the file. Identical uploads share storage and can
    /// reuse earlier results.
    pub sha256: String,
    pub size_bytes: u64,
    pub uploaded_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_documents_are_not_extracted() {
        assert!(!DocumentKind::Unknown.is_extractable());
        assert!(DocumentKind::Receipt.is_extractable());
    }

    #[test]
    fn kinds_serialise_as_snake_case() {
        let json = serde_json::to_string(&DocumentKind::Receipt).unwrap();
        assert_eq!(json, "\"receipt\"");
    }
}
