//! A document's current state, derived by folding its event log.
//!
//! Status is computed from events, not stored. That removes a whole class of
//! bugs where a status column says "completed" while part of the work failed.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::document::{Document, DocumentKind};
use crate::events::{DocumentEvent, ReviewDecision, Stage};
use crate::extraction::{Confidence, ExtractedField};

#[derive(Debug, Error, PartialEq, Eq)]
pub enum StateError {
    #[error("the first event in a stream must be `uploaded`")]
    NotUploaded,
    #[error("the document was already uploaded")]
    AlreadyUploaded,
    #[error("field `{0}` was reviewed but never extracted")]
    UnknownField(String),
}

/// Where a document is in the pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DocumentStatus {
    Received,
    Classified,
    /// Extraction finished but some fields fall below the auto-approve threshold
    /// and have not been reviewed yet.
    NeedsReview {
        pending_fields: Vec<String>,
    },
    /// Every field is either confident enough or has been reviewed.
    Ready,
    /// The most recent stage failed. A later successful event clears this, so a
    /// retry that works moves the document on.
    Failed {
        stage: Stage,
        reason: String,
        retryable: bool,
    },
}

/// One field's latest extraction and any review of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FieldState {
    pub extracted: ExtractedField,
    pub review: Option<ReviewDecision>,
}

impl FieldState {
    fn is_settled(&self, auto_approve: Confidence) -> bool {
        self.review.is_some() || self.extracted.confidence.meets(auto_approve)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DocumentState {
    pub document: Document,
    pub kind: Option<DocumentKind>,
    pub fields: BTreeMap<String, FieldState>,
    pub extraction_completed: bool,
    pub last_failure: Option<(Stage, String, bool)>,
    /// Number of events applied. Must match the stream length.
    pub version: u64,
}

impl DocumentState {
    /// Rebuilds state from a full event stream.
    pub fn from_events<'a>(
        events: impl IntoIterator<Item = &'a DocumentEvent>,
    ) -> Result<Self, StateError> {
        let mut events = events.into_iter();
        let Some(DocumentEvent::Uploaded { document }) = events.next() else {
            return Err(StateError::NotUploaded);
        };
        let mut state = Self {
            document: document.clone(),
            kind: None,
            fields: BTreeMap::new(),
            extraction_completed: false,
            last_failure: None,
            version: 1,
        };
        for event in events {
            state.apply(event)?;
        }
        Ok(state)
    }

    /// Applies one event. Any successful event clears an earlier failure.
    pub fn apply(&mut self, event: &DocumentEvent) -> Result<(), StateError> {
        match event {
            DocumentEvent::Uploaded { .. } => return Err(StateError::AlreadyUploaded),
            DocumentEvent::Classified { kind, .. } => {
                self.kind = Some(*kind);
                self.last_failure = None;
            }
            DocumentEvent::FieldExtracted { field, .. } => {
                // A re-extraction replaces the value and drops any stale review.
                self.fields.insert(
                    field.name.clone(),
                    FieldState {
                        extracted: field.clone(),
                        review: None,
                    },
                );
                self.last_failure = None;
            }
            DocumentEvent::ExtractionCompleted => {
                self.extraction_completed = true;
                self.last_failure = None;
            }
            DocumentEvent::FieldReviewed {
                field_name, review, ..
            } => {
                let field = self
                    .fields
                    .get_mut(field_name)
                    .ok_or_else(|| StateError::UnknownField(field_name.clone()))?;
                field.review = Some(review.clone());
            }
            DocumentEvent::ProcessingFailed {
                stage,
                reason,
                retryable,
            } => {
                self.last_failure = Some((*stage, reason.clone(), *retryable));
            }
        }
        self.version += 1;
        Ok(())
    }

    /// Derives the status. Fields at or above `auto_approve` need no review.
    #[must_use]
    pub fn status(&self, auto_approve: Confidence) -> DocumentStatus {
        if let Some((stage, reason, retryable)) = &self.last_failure {
            return DocumentStatus::Failed {
                stage: *stage,
                reason: reason.clone(),
                retryable: *retryable,
            };
        }
        if self.extraction_completed {
            let pending_fields: Vec<String> = self
                .fields
                .iter()
                .filter(|(_, field)| !field.is_settled(auto_approve))
                .map(|(name, _)| name.clone())
                .collect();
            return if pending_fields.is_empty() {
                DocumentStatus::Ready
            } else {
                DocumentStatus::NeedsReview { pending_fields }
            };
        }
        if self.kind.is_some() {
            DocumentStatus::Classified
        } else {
            DocumentStatus::Received
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::extraction::FieldValue;
    use crate::ids::DocumentId;

    fn threshold() -> Confidence {
        Confidence::new(0.9).unwrap()
    }

    fn uploaded() -> DocumentEvent {
        DocumentEvent::Uploaded {
            document: Document {
                id: DocumentId::new(),
                filename: "receipt.png".into(),
                content_type: "image/png".into(),
                sha256: "ab".repeat(32),
                size_bytes: 1024,
                uploaded_at: Utc::now(),
            },
        }
    }

    fn extracted(name: &str, confidence: f32) -> DocumentEvent {
        DocumentEvent::FieldExtracted {
            field: ExtractedField {
                name: name.into(),
                value: FieldValue::Text("value".into()),
                raw_text: "value".into(),
                confidence: Confidence::new(confidence).unwrap(),
                evidence: vec![],
            },
            model: "test-model".into(),
        }
    }

    fn classified() -> DocumentEvent {
        DocumentEvent::Classified {
            kind: DocumentKind::Receipt,
            confidence: Confidence::new(0.98).unwrap(),
            model: "test-model".into(),
        }
    }

    fn failed(stage: Stage) -> DocumentEvent {
        DocumentEvent::ProcessingFailed {
            stage,
            reason: "model timed out".into(),
            retryable: true,
        }
    }

    #[test]
    fn a_stream_must_start_with_an_upload() {
        let events = [classified()];
        assert_eq!(
            DocumentState::from_events(&events),
            Err(StateError::NotUploaded)
        );
    }

    #[test]
    fn confident_fields_make_the_document_ready() {
        let events = [
            uploaded(),
            classified(),
            extracted("total", 0.97),
            DocumentEvent::ExtractionCompleted,
        ];
        let state = DocumentState::from_events(&events).unwrap();
        assert_eq!(state.status(threshold()), DocumentStatus::Ready);
        assert_eq!(state.version, 4);
    }

    #[test]
    fn low_confidence_fields_wait_for_review() {
        let events = [
            uploaded(),
            classified(),
            extracted("total", 0.97),
            extracted("date", 0.42),
            DocumentEvent::ExtractionCompleted,
        ];
        let state = DocumentState::from_events(&events).unwrap();
        assert_eq!(
            state.status(threshold()),
            DocumentStatus::NeedsReview {
                pending_fields: vec!["date".into()]
            }
        );
    }

    #[test]
    fn a_review_settles_a_pending_field() {
        let events = [
            uploaded(),
            classified(),
            extracted("date", 0.42),
            DocumentEvent::ExtractionCompleted,
            DocumentEvent::FieldReviewed {
                field_name: "date".into(),
                review: ReviewDecision::Confirmed,
                reviewer: "kenneth".into(),
            },
        ];
        let state = DocumentState::from_events(&events).unwrap();
        assert_eq!(state.status(threshold()), DocumentStatus::Ready);
    }

    #[test]
    fn re_extraction_discards_a_stale_review() {
        let events = [
            uploaded(),
            extracted("date", 0.42),
            DocumentEvent::FieldReviewed {
                field_name: "date".into(),
                review: ReviewDecision::Confirmed,
                reviewer: "kenneth".into(),
            },
            extracted("date", 0.50),
            DocumentEvent::ExtractionCompleted,
        ];
        let state = DocumentState::from_events(&events).unwrap();
        assert!(matches!(
            state.status(threshold()),
            DocumentStatus::NeedsReview { .. }
        ));
    }

    #[test]
    fn a_failure_is_never_hidden_behind_earlier_progress() {
        let events = [uploaded(), classified(), failed(Stage::Extraction)];
        let state = DocumentState::from_events(&events).unwrap();
        assert!(matches!(
            state.status(threshold()),
            DocumentStatus::Failed {
                stage: Stage::Extraction,
                retryable: true,
                ..
            }
        ));
    }

    #[test]
    fn a_successful_retry_clears_the_failure() {
        let events = [
            uploaded(),
            classified(),
            failed(Stage::Extraction),
            extracted("total", 0.99),
            DocumentEvent::ExtractionCompleted,
        ];
        let state = DocumentState::from_events(&events).unwrap();
        assert_eq!(state.status(threshold()), DocumentStatus::Ready);
    }

    #[test]
    fn reviewing_an_unknown_field_is_rejected() {
        let events = [
            uploaded(),
            DocumentEvent::FieldReviewed {
                field_name: "missing".into(),
                review: ReviewDecision::Confirmed,
                reviewer: "kenneth".into(),
            },
        ];
        assert_eq!(
            DocumentState::from_events(&events),
            Err(StateError::UnknownField("missing".into()))
        );
    }
}
