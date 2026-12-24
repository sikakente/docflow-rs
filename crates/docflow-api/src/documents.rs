//! `POST /documents` and `GET /documents/{id}`.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::multipart::{Multipart, MultipartRejection};
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use chrono::{DateTime, Utc};
use docflow_core::events::DocumentEvent;
use docflow_core::state::{FieldState, ReprocessError};
use docflow_core::{Document, DocumentId, DocumentKind, DocumentState, DocumentStatus, MediaType};
use docflow_store::{ContentHash, EventStoreError, PutOutcome};
use serde::Serialize;

use crate::problem::Problem;
use crate::processing::Run;
use crate::state::AppState;

/// Longest filename kept. Filenames are display metadata only; storage keys
/// come from the content hash.
const MAX_FILENAME_CHARS: usize = 255;

#[derive(Debug, Serialize)]
pub struct Accepted {
    pub id: DocumentId,
    pub sha256: String,
    /// True when these exact bytes were already stored by an earlier upload.
    pub deduplicated: bool,
}

#[derive(Debug, Serialize)]
pub struct DocumentView {
    pub id: DocumentId,
    #[serde(flatten)]
    pub status: DocumentStatus,
    pub kind: Option<DocumentKind>,
    pub fields: BTreeMap<String, FieldState>,
    /// Sequence of the last event. Later write endpoints take it back as the
    /// expected version, for optimistic concurrency.
    pub version: u64,
    /// When the last event was recorded.
    pub updated_at: DateTime<Utc>,
    /// Nothing will move this document on by itself, as far as its log can
    /// tell. `POST /documents/{id}/reprocess` is accepted exactly when this
    /// is true.
    pub stuck: bool,
    pub document: Document,
}

/// A document's state, and when it last changed.
pub(crate) struct Loaded {
    pub folded: DocumentState,
    pub updated_at: DateTime<Utc>,
}

struct Upload {
    filename: String,
    declared: Option<String>,
    bytes: Bytes,
}

/// Accepts a file, stores it by content hash, records `Uploaded` and starts
/// processing.
///
/// Returns 202 because processing (classification and extraction) happens
/// in the worker. The body has the id to poll with `GET /documents/{id}`.
pub async fn upload(
    State(state): State<AppState>,
    multipart: Result<Multipart, MultipartRejection>,
) -> Result<Response, Problem> {
    let multipart = multipart.map_err(|rejection| {
        Problem::new(rejection.status(), "expected a multipart/form-data body")
    })?;
    let upload = read_file_part(multipart).await?;
    if upload.bytes.len() > state.max_upload_bytes {
        return Err(too_large(state.max_upload_bytes));
    }
    let media_type = check_media_type(&upload)?;

    let hash = ContentHash::of(&upload.bytes);
    let size_bytes = upload.bytes.len() as u64;
    // Store bytes before recording the event: an event must never point at an
    // object that doesn't exist. If the append below fails, the object is left
    // without an event, which is harmless because the next upload of the same
    // bytes reuses it.
    let outcome = state
        .blobs
        .put(hash, upload.bytes, media_type.as_mime())
        .await
        .map_err(|err| Problem::unavailable("object storage", &err))?;

    let id = DocumentId::new();
    tracing::Span::current().record("document.id", tracing::field::display(id));
    let uploaded = DocumentEvent::Uploaded {
        document: Document {
            id,
            filename: upload.filename,
            content_type: media_type.as_mime().to_owned(),
            sha256: hash.to_hex(),
            size_bytes,
            uploaded_at: Utc::now(),
        },
    };
    state
        .events
        .append(id, 0, &[uploaded])
        .await
        .map_err(|err| store_problem(&err))?;
    tracing::info!(document_id = %id, sha256 = %hash, ?outcome, "document uploaded");

    let run = Run {
        document_id: id,
        requested_at: 1,
    };
    start(&state, run).await.map_err(|StartUnconfirmed| {
        Problem::new(
            StatusCode::SERVICE_UNAVAILABLE,
            format!(
                "document {id} was stored, but processing could not be confirmed as started; \
                 check GET /documents/{id} before uploading it again"
            ),
        )
    })?;

    let body = Accepted {
        id,
        sha256: hash.to_hex(),
        deduplicated: outcome == PutOutcome::AlreadyExists,
    };
    Ok((
        StatusCode::ACCEPTED,
        [(header::LOCATION, format!("/documents/{id}"))],
        Json(body),
    )
        .into_response())
}

/// Folds the document's events into its current state.
pub async fn get(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<DocumentView>, Problem> {
    let id = parse_id(&id)?;
    let loaded = load(&state, id).await?;
    Ok(Json(DocumentView::new(loaded, &state)))
}

impl DocumentView {
    pub(crate) fn new(loaded: Loaded, state: &AppState) -> Self {
        let stuck = loaded.check_reprocess(state).is_ok();
        let Loaded { folded, updated_at } = loaded;
        Self {
            id: folded.document.id,
            status: folded.status(state.auto_approve),
            kind: folded.kind,
            fields: folded.fields,
            version: folded.version,
            updated_at,
            stuck,
            document: folded.document,
        }
    }
}

impl Loaded {
    pub(crate) fn check_reprocess(&self, state: &AppState) -> Result<(), ReprocessError> {
        let idle = Utc::now() - self.updated_at;
        self.folded.check_reprocess(idle, state.stuck_after)
    }
}

/// Parses the id in the path, and puts it on the request's span.
pub(crate) fn parse_id(id: &str) -> Result<DocumentId, Problem> {
    let id = id
        .parse()
        .map_err(|_| Problem::bad_request(format!("`{id}` is not a valid document id")))?;
    tracing::Span::current().record("document.id", tracing::field::display(id));
    Ok(id)
}

/// Loads and folds a document's stream. 404 for an unknown id.
pub(crate) async fn load(state: &AppState, id: DocumentId) -> Result<Loaded, Problem> {
    let events = state
        .events
        .load(id)
        .await
        .map_err(|err| store_problem(&err))?;
    let Some(last) = events.last() else {
        return Err(Problem::not_found(format!("no document with id {id}")));
    };
    let folded = DocumentState::from_events(events.iter().map(|recorded| &recorded.event))
        .map_err(|err| Problem::internal(&err))?;
    Ok(Loaded {
        folded,
        updated_at: last.recorded_at,
    })
}

/// Restate didn't confirm a start, and the log doesn't show the run at work.
pub(crate) struct StartUnconfirmed;

/// Starts `run`, and records it in the document's log if that fails.
///
/// Usually a failure means nothing will process the document. Rather than
/// answer 202 for one that may sit at `received` forever, the failure is
/// appended and the caller tells the client.
///
/// An error doesn't prove that, though: Restate may have accepted the request
/// and the reply got lost. If the log has already moved on, the document is
/// being worked on and the start counts as accepted after all. If the worker
/// writes later, it carries on after the failure recorded here
/// (`append_once`).
pub(crate) async fn start(state: &AppState, run: Run) -> Result<(), StartUnconfirmed> {
    let Err(error) = state.processing.start(run).await else {
        return Ok(());
    };
    let id = run.document_id;
    let failed = DocumentEvent::start_failed(error.to_string());
    match state.events.append(id, run.requested_at, &[failed]).await {
        Ok(_) => {}
        // Only a worker writes to a document that was just uploaded or
        // re-driven: another re-drive is refused while this one is fresh.
        Err(EventStoreError::Conflict { .. }) => {
            tracing::warn!(document_id = %id, %error, "start reported as failed, but the worker is running");
            return Ok(());
        }
        Err(append) => {
            tracing::error!(document_id = %id, error = %append, "could not record the failure to start");
        }
    }
    tracing::error!(document_id = %id, %error, "processing not confirmed as started");
    Err(StartUnconfirmed)
}

/// Reads the first part named `file`. Other parts are ignored so clients can
/// send extra form fields without breaking; later days may give them meaning.
async fn read_file_part(mut multipart: Multipart) -> Result<Upload, Problem> {
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|err| multipart_problem(&err))?
    {
        if field.name() != Some("file") {
            continue;
        }
        let filename = clean_filename(field.file_name().unwrap_or_default());
        let declared = field.content_type().map(str::to_owned);
        let bytes = field.bytes().await.map_err(|err| multipart_problem(&err))?;
        return Ok(Upload {
            filename,
            declared,
            bytes,
        });
    }
    Err(Problem::bad_request("the form must have a `file` part"))
}

fn check_media_type(upload: &Upload) -> Result<MediaType, Problem> {
    if upload.bytes.is_empty() {
        return Err(Problem::bad_request("the uploaded file is empty"));
    }
    let unsupported = |detail: String| Problem::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, detail);
    let sniffed = MediaType::sniff(&upload.bytes)
        .ok_or_else(|| unsupported("only PNG, JPEG and PDF files are accepted".into()))?;
    match upload.declared.as_deref() {
        // Generic or missing types carry no claim to contradict.
        None | Some("application/octet-stream") => Ok(sniffed),
        Some(declared) if MediaType::from_mime(declared) == Some(sniffed) => Ok(sniffed),
        Some(declared) => Err(unsupported(format!(
            "the file was declared as `{declared}` but its content is {}",
            sniffed.as_mime()
        ))),
    }
}

/// Keeps the last path component only, so a filename can't smuggle in a path.
fn clean_filename(raw: &str) -> String {
    let name = raw.rsplit(['/', '\\']).next().unwrap_or_default().trim();
    let name: String = name
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_FILENAME_CHARS)
        .collect();
    if name.is_empty() {
        "upload".into()
    } else {
        name
    }
}

fn multipart_problem(err: &axum::extract::multipart::MultipartError) -> Problem {
    let status = err.status();
    if status == StatusCode::PAYLOAD_TOO_LARGE {
        Problem::new(status, "the upload is larger than the server accepts")
    } else {
        Problem::new(
            status,
            format!("malformed multipart body: {}", err.body_text()),
        )
    }
}

fn too_large(limit: usize) -> Problem {
    Problem::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        format!("files may be at most {limit} bytes"),
    )
}

pub(crate) fn store_problem(err: &EventStoreError) -> Problem {
    match err {
        EventStoreError::Backend(_) => Problem::unavailable("the event store", err),
        // A conflict on a fresh id, or an unreadable stream, is a bug or data
        // damage, not a client error.
        EventStoreError::Conflict { .. } | EventStoreError::Corrupt { .. } => {
            Problem::internal(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::clean_filename;

    #[test]
    fn filenames_lose_paths_and_control_characters() {
        assert_eq!(clean_filename("../../etc/passwd"), "passwd");
        assert_eq!(clean_filename(r"C:\scans\receipt.png"), "receipt.png");
        assert_eq!(clean_filename("a\u{0}b.pdf"), "ab.pdf");
        assert_eq!(clean_filename("  "), "upload");
    }
}
