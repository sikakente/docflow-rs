//! A document's current state, derived by folding its event log.
//!
//! Status is computed from events, not stored. That removes a whole class of
//! bugs where a status column says "completed" while part of the work failed.

use std::collections::BTreeMap;

use chrono::TimeDelta;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::currency::is_iso_4217;
use crate::document::{Document, DocumentKind};
use crate::events::{DocumentEvent, ReviewDecision, Stage};
use crate::extraction::{Confidence, ExtractedField, FieldValue};
use crate::reconcile::Flag;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum StateError {
    #[error("the first event in a stream must be `uploaded`")]
    NotUploaded,
    #[error("the document was already uploaded")]
    AlreadyUploaded,
    #[error("field `{0}` was reviewed or flagged but never extracted")]
    UnknownField(String),
}

/// Why a review can't be recorded. Checked before `FieldReviewed` is
/// appended, so the log only holds reviews that make sense.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ReviewError {
    #[error("the document has no field `{0}`")]
    UnknownField(String),
    #[error("extraction hasn't finished, so fields can't be reviewed yet")]
    NotExtracted,
    #[error("a correction must keep the field's type: expected {expected}, got {actual}")]
    TypeMismatch {
        expected: &'static str,
        actual: &'static str,
    },
    #[error("`{0}` is not an ISO 4217 currency code")]
    UnknownCurrency(String),
    #[error("a rejection needs a reason")]
    MissingReason,
}

/// Why a document can't be re-driven.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ReprocessError {
    /// Starting again would throw away finished work and any reviews of it.
    #[error("extraction has finished, so there is nothing to re-drive")]
    Completed,
    #[error("the document may still be processing")]
    InProgress,
}

/// Where a document is in the pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DocumentStatus {
    Received,
    Classified,
    /// Extraction finished but some fields fall below the auto-approve threshold
    /// and have not been reviewed yet. With no pending fields, nothing was
    /// read from the page at all, and a person has to look at the document.
    NeedsReview {
        pending_fields: Vec<String>,
    },
    /// There are fields, and each is either confident enough or reviewed.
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
    /// Reconciliation rules this value broke. Any flag means review is needed,
    /// however confident the model was.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flags: Vec<Flag>,
    pub review: Option<ReviewDecision>,
}

impl FieldState {
    fn is_settled(&self, auto_approve: Confidence) -> bool {
        self.review.is_some()
            || (self.flags.is_empty() && self.extracted.confidence.meets(auto_approve))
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
                // Every extraction starts by classifying. Fields from an
                // earlier one must not mix with the new ones: a second pass
                // may find fewer line items.
                self.start_over();
                self.kind = Some(*kind);
            }
            DocumentEvent::FieldExtracted { field, .. } => {
                // A re-extraction replaces the value and drops any stale review.
                self.fields.insert(
                    field.name.clone(),
                    FieldState {
                        extracted: field.clone(),
                        flags: Vec::new(),
                        review: None,
                    },
                );
                self.last_failure = None;
            }
            DocumentEvent::FieldFlagged {
                field_name,
                rule,
                detail,
            } => {
                let field = self
                    .fields
                    .get_mut(field_name)
                    .ok_or_else(|| StateError::UnknownField(field_name.clone()))?;
                field.flags.push(Flag {
                    field_name: field_name.clone(),
                    rule: *rule,
                    detail: detail.clone(),
                });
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
            DocumentEvent::ReprocessingRequested { .. } => self.start_over(),
        }
        self.version += 1;
        Ok(())
    }

    /// Forgets everything but the upload itself.
    fn start_over(&mut self) {
        self.kind = None;
        self.fields.clear();
        self.extraction_completed = false;
        self.last_failure = None;
    }

    /// Checks that the document is stuck, so that processing it again is
    /// useful. `idle` is the time since its last event.
    ///
    /// Some logs say outright that no more is coming: a failure that won't be
    /// retried, or a start that wasn't confirmed. Others just stop, when a
    /// process died before the start or Restate paused the run. Silence is
    /// the only sign of those, so they count once `idle` reaches
    /// `stuck_after`. That is a guess, and re-driving on a wrong guess is
    /// safe: whichever run appends first wins, and the other one stops.
    pub fn check_reprocess(
        &self,
        idle: TimeDelta,
        stuck_after: TimeDelta,
    ) -> Result<(), ReprocessError> {
        match &self.last_failure {
            Some((_, _, false) | (Stage::Ingest, _, true)) => Ok(()),
            _ if self.extraction_completed => Err(ReprocessError::Completed),
            _ if idle >= stuck_after => Ok(()),
            _ => Err(ReprocessError::InProgress),
        }
    }

    /// Checks that `review` can be recorded for `field_name`: the field
    /// exists, extraction has finished, and a correction keeps the field's
    /// type, so a date can't be "corrected" into free text.
    pub fn check_review(
        &self,
        field_name: &str,
        review: &ReviewDecision,
    ) -> Result<(), ReviewError> {
        let field = self
            .fields
            .get(field_name)
            .ok_or_else(|| ReviewError::UnknownField(field_name.to_owned()))?;
        if !self.extraction_completed {
            return Err(ReviewError::NotExtracted);
        }
        match review {
            ReviewDecision::Rejected { reason } if reason.trim().is_empty() => {
                Err(ReviewError::MissingReason)
            }
            ReviewDecision::Confirmed | ReviewDecision::Rejected { .. } => Ok(()),
            ReviewDecision::Corrected { value } => {
                let expected = field.extracted.value.type_name();
                if value.type_name() != expected {
                    return Err(ReviewError::TypeMismatch {
                        expected,
                        actual: value.type_name(),
                    });
                }
                match value {
                    FieldValue::Money { currency, .. } if !is_iso_4217(currency) => {
                        Err(ReviewError::UnknownCurrency(currency.clone()))
                    }
                    _ => Ok(()),
                }
            }
        }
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
            // "Every field is fine" is also true of no fields, which is how a
            // kind without a schema, or a blank page, comes back.
            return if pending_fields.is_empty() && !self.fields.is_empty() {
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
    fn a_document_nothing_was_read_from_is_never_ready() {
        // How an invoice or a letter ends up today: classified as unknown,
        // with no fields that could be pending.
        let events = [
            uploaded(),
            DocumentEvent::Classified {
                kind: DocumentKind::Unknown,
                confidence: Confidence::new(0.97).unwrap(),
                model: "test-model".into(),
            },
            DocumentEvent::ExtractionCompleted,
        ];
        let state = DocumentState::from_events(&events).unwrap();
        assert_eq!(
            state.status(threshold()),
            DocumentStatus::NeedsReview {
                pending_fields: vec![]
            }
        );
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

    fn flagged(name: &str) -> DocumentEvent {
        DocumentEvent::FieldFlagged {
            field_name: name.into(),
            rule: crate::reconcile::Rule::LineItemsMatchTotal,
            detail: "line items sum to 775 but the total is 1775".into(),
        }
    }

    fn reviewed(name: &str, review: ReviewDecision) -> DocumentEvent {
        DocumentEvent::FieldReviewed {
            field_name: name.into(),
            review,
            reviewer: "kenneth".into(),
        }
    }

    #[test]
    fn a_flag_needs_review_even_when_the_model_was_confident() {
        let mut events = vec![
            uploaded(),
            classified(),
            extracted("total", 0.99),
            flagged("total"),
            DocumentEvent::ExtractionCompleted,
        ];
        let state = DocumentState::from_events(&events).unwrap();
        assert_eq!(
            state.status(threshold()),
            DocumentStatus::NeedsReview {
                pending_fields: vec!["total".into()]
            }
        );

        events.push(reviewed("total", ReviewDecision::Confirmed));
        let state = DocumentState::from_events(&events).unwrap();
        assert_eq!(state.status(threshold()), DocumentStatus::Ready);
    }

    #[test]
    fn re_extraction_clears_flags() {
        let events = [
            uploaded(),
            extracted("total", 0.99),
            flagged("total"),
            extracted("total", 0.99),
            DocumentEvent::ExtractionCompleted,
        ];
        let state = DocumentState::from_events(&events).unwrap();
        assert_eq!(state.status(threshold()), DocumentStatus::Ready);
    }

    #[test]
    fn a_new_extraction_replaces_every_field_of_the_last_one() {
        let events = [
            uploaded(),
            classified(),
            extracted("line_items[0].amount", 0.99),
            extracted("line_items[1].amount", 0.99),
            classified(),
            extracted("line_items[0].amount", 0.99),
            DocumentEvent::ExtractionCompleted,
        ];
        let state = DocumentState::from_events(&events).unwrap();
        let fields: Vec<_> = state.fields.keys().collect();
        assert_eq!(fields, ["line_items[0].amount"]);
    }

    fn check_reprocess(events: &[DocumentEvent], idle_mins: i64) -> Result<(), ReprocessError> {
        DocumentState::from_events(events)
            .unwrap()
            .check_reprocess(TimeDelta::minutes(idle_mins), TimeDelta::minutes(15))
    }

    #[test]
    fn a_document_is_stuck_when_its_log_says_so_or_goes_quiet() {
        let gave_up = DocumentEvent::ProcessingFailed {
            stage: Stage::Extraction,
            reason: "gave up".into(),
            retryable: false,
        };
        assert_eq!(check_reprocess(&[uploaded(), gave_up], 0), Ok(()));
        let not_started = DocumentEvent::start_failed("timed out".into());
        assert_eq!(check_reprocess(&[uploaded(), not_started], 0), Ok(()));

        // Never started, waiting to retry, or cut off halfway: only time tells.
        for events in [
            vec![uploaded()],
            vec![uploaded(), failed(Stage::Extraction)],
            vec![uploaded(), classified(), extracted("total", 0.9)],
        ] {
            let early = check_reprocess(&events, 14);
            assert_eq!(early, Err(ReprocessError::InProgress));
            assert_eq!(check_reprocess(&events, 15), Ok(()));
        }
    }

    #[test]
    fn a_finished_document_is_never_stuck() {
        let events = [
            uploaded(),
            classified(),
            extracted("total", 0.4),
            DocumentEvent::ExtractionCompleted,
        ];
        let result = check_reprocess(&events, 60 * 24);
        assert_eq!(result, Err(ReprocessError::Completed));
    }

    #[test]
    fn a_re_drive_starts_again_from_the_upload() {
        let events = [
            uploaded(),
            classified(),
            extracted("total", 0.97),
            failed(Stage::Extraction),
            DocumentEvent::ReprocessingRequested {
                requested_by: "kenneth".into(),
            },
        ];
        let state = DocumentState::from_events(&events).unwrap();
        assert_eq!(state.status(threshold()), DocumentStatus::Received);
        assert!(state.fields.is_empty());
        // It is processing again, so a second re-drive has to wait.
        let again = check_reprocess(&events, 0);
        assert_eq!(again, Err(ReprocessError::InProgress));
    }

    #[test]
    fn reviews_wait_for_extraction_to_finish() {
        let state = DocumentState::from_events(&[uploaded(), extracted("date", 0.4)]).unwrap();
        assert_eq!(
            state.check_review("date", &ReviewDecision::Confirmed),
            Err(ReviewError::NotExtracted)
        );
        assert_eq!(
            state.check_review("nope", &ReviewDecision::Confirmed),
            Err(ReviewError::UnknownField("nope".into()))
        );
    }

    #[test]
    fn corrections_keep_the_field_type_and_rejections_need_a_reason() {
        let events = [
            uploaded(),
            extracted("merchant", 0.4),
            DocumentEvent::ExtractionCompleted,
        ];
        let state = DocumentState::from_events(&events).unwrap();
        let text = ReviewDecision::Corrected {
            value: FieldValue::Text("SPECIMEN BAKERY".into()),
        };
        assert_eq!(state.check_review("merchant", &text), Ok(()));

        let money = ReviewDecision::Corrected {
            value: FieldValue::Money {
                amount_minor: 100,
                currency: "GBP".into(),
            },
        };
        assert_eq!(
            state.check_review("merchant", &money),
            Err(ReviewError::TypeMismatch {
                expected: "text",
                actual: "money"
            })
        );
        let blank = ReviewDecision::Rejected { reason: " ".into() };
        assert_eq!(
            state.check_review("merchant", &blank),
            Err(ReviewError::MissingReason)
        );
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
