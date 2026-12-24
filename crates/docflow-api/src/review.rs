//! `POST /documents/{id}/fields/{name}/review`: a person settles one field.
//!
//! The body is the decision plus who made it:
//!
//! ```json
//! {"reviewer": "kenneth", "decision": "confirmed"}
//! {"reviewer": "kenneth", "decision": "corrected", "value": {"type": "date", "value": "2026-12-19"}}
//! {"reviewer": "kenneth", "decision": "rejected", "reason": "not on the page"}
//! ```
//!
//! `expected_version` is optional. When given, the review is refused if the
//! document has changed since the reviewer loaded it, so a decision is never
//! made against values the reviewer didn't see.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use chrono::Utc;
use docflow_core::events::{DocumentEvent, ReviewDecision};
use docflow_core::state::ReviewError;
use docflow_store::EventStoreError;
use serde::Deserialize;

use crate::documents::{self, DocumentView, Loaded};
use crate::problem::Problem;
use crate::state::AppState;

/// Longest name kept. There is no authentication yet, so this is a
/// label, not an identity (see the roadmap).
const MAX_NAME_CHARS: usize = 100;

#[derive(Debug, Deserialize)]
pub struct ReviewRequest {
    pub reviewer: String,
    #[serde(flatten)]
    pub review: ReviewDecision,
    pub expected_version: Option<u64>,
}

/// Records `FieldReviewed` and returns the document as it now stands.
pub async fn review(
    State(state): State<AppState>,
    Path((id, field_name)): Path<(String, String)>,
    request: Result<Json<ReviewRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<DocumentView>, Problem> {
    let id = documents::parse_id(&id)?;
    let Json(request) = request.map_err(|rejection| {
        Problem::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("invalid review: {}", rejection.body_text()),
        )
    })?;
    let reviewer = person("reviewer", &request.reviewer)?;

    let Loaded { mut folded, .. } = documents::load(&state, id).await?;
    if let Some(expected) = request.expected_version
        && expected != folded.version
    {
        return Err(changed(folded.version));
    }
    folded
        .check_review(&field_name, &request.review)
        .map_err(|error| review_problem(&error))?;

    let event = DocumentEvent::FieldReviewed {
        field_name: field_name.clone(),
        review: request.review,
        reviewer: reviewer.to_owned(),
    };
    let recorded = match state
        .events
        .append(id, folded.version, std::slice::from_ref(&event))
        .await
    {
        Ok(recorded) => recorded,
        // Someone else wrote in between. Their change may affect this field,
        // so the reviewer reloads rather than the server retrying blindly.
        Err(EventStoreError::Conflict { actual, .. }) => return Err(changed(actual)),
        Err(error) => return Err(documents::store_problem(&error)),
    };
    folded
        .apply(&event)
        .map_err(|error| Problem::internal(&error))?;
    tracing::info!(document_id = %id, field = %field_name, %reviewer, "field reviewed");
    let updated_at = recorded
        .last()
        .map_or_else(Utc::now, |last| last.recorded_at);
    let loaded = Loaded { folded, updated_at };
    Ok(Json(DocumentView::new(loaded, &state)))
}

/// Checks the name of whoever is making a request, sent as `field`.
pub(crate) fn person<'a>(field: &str, name: &'a str) -> Result<&'a str, Problem> {
    let name = name.trim();
    // Control characters include NUL, which Postgres can't store in JSON.
    if name.is_empty()
        || name.chars().count() > MAX_NAME_CHARS
        || name.chars().any(char::is_control)
    {
        return Err(Problem::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("`{field}` must be 1 to {MAX_NAME_CHARS} printable characters"),
        ));
    }
    Ok(name)
}

fn changed(version: u64) -> Problem {
    Problem::new(
        StatusCode::CONFLICT,
        format!("the document has changed (now at version {version}); reload it and review again"),
    )
}

fn review_problem(error: &ReviewError) -> Problem {
    let status = match error {
        ReviewError::UnknownField(_) => StatusCode::NOT_FOUND,
        ReviewError::NotExtracted => StatusCode::CONFLICT,
        ReviewError::TypeMismatch { .. }
        | ReviewError::UnknownCurrency(_)
        | ReviewError::MissingReason => StatusCode::UNPROCESSABLE_ENTITY,
    };
    Problem::new(status, error.to_string())
}
