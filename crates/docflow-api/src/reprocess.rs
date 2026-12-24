//! `POST /documents/{id}/reprocess`: process a stuck document again (ADR 0008).
//!
//! ```json
//! {"requested_by": "kenneth"}
//! ```
//!
//! The request is an event, appended at the version this handler read. That
//! one append settles every race: of two re-drives, one gets the position and
//! the other a 409, and a run still going from before can't append any more.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use docflow_core::events::DocumentEvent;
use docflow_store::EventStoreError;
use serde::Deserialize;

use crate::documents::{self, DocumentView, StartUnconfirmed};
use crate::problem::Problem;
use crate::processing::Run;
use crate::review;
use crate::state::AppState;

#[derive(Debug, Deserialize)]
pub struct ReprocessRequest {
    pub requested_by: String,
}

/// Records `ReprocessingRequested`, starts a new run and returns the document
/// as it now stands. 409 if it isn't stuck.
pub async fn reprocess(
    State(state): State<AppState>,
    Path(id): Path<String>,
    request: Result<Json<ReprocessRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<(StatusCode, Json<DocumentView>), Problem> {
    let id = documents::parse_id(&id)?;
    let Json(request) = request.map_err(|rejection| {
        Problem::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("invalid request: {}", rejection.body_text()),
        )
    })?;
    let requested_by = review::person("requested_by", &request.requested_by)?;

    let mut loaded = documents::load(&state, id).await?;
    loaded.check_reprocess(&state).map_err(|error| {
        let detail = format!("document {id} can't be re-driven: {error}");
        Problem::new(StatusCode::CONFLICT, detail)
    })?;

    let event = DocumentEvent::ReprocessingRequested {
        requested_by: requested_by.to_owned(),
    };
    match state
        .events
        .append(id, loaded.folded.version, std::slice::from_ref(&event))
        .await
    {
        Ok(recorded) => {
            if let Some(last) = recorded.last() {
                loaded.updated_at = last.recorded_at;
            }
        }
        Err(EventStoreError::Conflict { .. }) => {
            return Err(Problem::new(
                StatusCode::CONFLICT,
                format!("document {id} has just changed, so it may not be stuck; reload it"),
            ));
        }
        Err(error) => return Err(documents::store_problem(&error)),
    }
    loaded
        .folded
        .apply(&event)
        .map_err(|error| Problem::internal(&error))?;
    let run = Run {
        document_id: id,
        requested_at: loaded.folded.version,
    };
    tracing::info!(document_id = %id, %requested_by, run = run.requested_at, "re-drive requested");

    documents::start(&state, run)
        .await
        .map_err(|StartUnconfirmed| {
            Problem::new(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("document {id} could not be confirmed as started; try again later"),
            )
        })?;
    Ok((
        StatusCode::ACCEPTED,
        Json(DocumentView::new(loaded, &state)),
    ))
}
