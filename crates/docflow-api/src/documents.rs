//! `POST /documents` and `GET /documents/{id}`.

use std::collections::BTreeMap;
use std::time::Duration;

use axum::Json;
use axum::extract::multipart::{Multipart, MultipartRejection};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use chrono::Utc;
use docflow_core::events::{DocumentEvent, Stage};
use docflow_core::state::FieldState;
use docflow_core::{Document, DocumentId, DocumentKind, DocumentState, DocumentStatus, MediaType};
use docflow_store::{Claim, ContentHash, EventStoreError, PutOutcome, UploadKey};
use serde::Serialize;
use tokio::time::timeout;

use crate::problem::Problem;
use crate::processing::StartError;
use crate::state::AppState;

/// Longest filename kept. Filenames are display metadata only; storage keys
/// come from the content hash.
const MAX_FILENAME_CHARS: usize = 255;

const IDEMPOTENCY_KEY: &str = "idempotency-key";
const MAX_KEY_CHARS: usize = 255;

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
    pub document: Document,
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
///
/// With an `Idempotency-Key`, sending the same upload again returns the same
/// document, and finishes whatever the earlier attempt didn't (ADR 0009).
pub async fn upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    multipart: Result<Multipart, MultipartRejection>,
) -> Result<Response, Problem> {
    let key = idempotency_key(&headers)?;
    let multipart = multipart.map_err(|rejection| {
        Problem::new(rejection.status(), "expected a multipart/form-data body")
    })?;
    let upload = timeout(state.limits.upload_timeout, read_file_part(multipart))
        .await
        .map_err(|_| too_slow(state.limits.upload_timeout))??;
    if upload.bytes.len() > state.max_upload_bytes {
        return Err(too_large(state.max_upload_bytes));
    }
    let media_type = check_media_type(&upload)?;

    let hash = ContentHash::of(&upload.bytes);
    let size_bytes = upload.bytes.len() as u64;
    let id = match &key {
        None => DocumentId::new(),
        Some(key) => claimed_id(&state, key, hash).await?,
    };
    tracing::Span::current().record("document.id", tracing::field::display(id));

    // Store bytes before recording the event: an event must never point at an
    // object that doesn't exist. If the append below fails, the object is left
    // without an event, which is harmless because the next upload of the same
    // bytes reuses it.
    let put = state.blobs.put(hash, upload.bytes, media_type.as_mime());
    let outcome = state
        .limits
        .step("object storage", put)
        .await?
        .map_err(|err| Problem::unavailable("object storage", &err))?;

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
    let appended = state
        .limits
        .step("the event store", state.events.append(id, 0, &[uploaded]))
        .await?;
    let needs_start = match appended {
        Ok(_) => {
            tracing::info!(document_id = %id, sha256 = %hash, ?outcome, "document uploaded");
            true
        }
        // An earlier request with this key got at least this far.
        Err(EventStoreError::Conflict { .. }) if key.is_some() => {
            tracing::info!(document_id = %id, "upload repeated");
            not_seen_by_worker(&state, id).await?
        }
        Err(err) => return Err(store_problem(&err)),
    };

    if needs_start && let Err(error) = state.processing.start(id).await {
        return Err(not_started(&state, id, &error).await);
    }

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

/// The key a client sent to make its upload safe to repeat, if it sent one.
fn idempotency_key(headers: &HeaderMap) -> Result<Option<UploadKey>, Problem> {
    let mut values = headers.get_all(IDEMPOTENCY_KEY).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    match value.to_str() {
        Ok(key) if (1..=MAX_KEY_CHARS).contains(&key.len()) && values.next().is_none() => {
            Ok(Some(UploadKey::of(key)))
        }
        _ => Err(Problem::bad_request(format!(
            "send one Idempotency-Key, of 1 to {MAX_KEY_CHARS} ASCII characters"
        ))),
    }
}

/// The document id for `key`: a new one, or the one an earlier upload got.
async fn claimed_id(
    state: &AppState,
    key: &UploadKey,
    hash: ContentHash,
) -> Result<DocumentId, Problem> {
    let sha256 = hash.to_hex();
    let claim = Claim {
        document_id: DocumentId::new(),
        sha256: sha256.clone(),
    };
    let claimed = state
        .limits
        .step("the event store", state.upload_keys.claim(key, claim))
        .await?
        .map_err(|err| Problem::unavailable("the event store", &err))?;
    if claimed.sha256 != sha256 {
        return Err(Problem::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "this Idempotency-Key was already used for a different file",
        ));
    }
    Ok(claimed.document_id)
}

/// Whether the log shows nothing but the upload, and perhaps an attempt to
/// start it that failed. Starting it again is then what the client is asking
/// for, and is harmless if it was running after all: Restate knows the start
/// by the document id.
async fn not_seen_by_worker(state: &AppState, id: DocumentId) -> Result<bool, Problem> {
    let events = state
        .limits
        .step("the event store", state.events.load(id))
        .await?
        .map_err(|err| store_problem(&err))?;
    Ok(events.iter().skip(1).all(|recorded| {
        matches!(
            recorded.event,
            DocumentEvent::ProcessingFailed {
                stage: Stage::Ingest,
                retryable: true,
                ..
            }
        )
    }))
}

/// Folds the document's events into its current state.
pub async fn get(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<DocumentView>, Problem> {
    let id = parse_id(&id)?;
    let folded = load(&state, id).await?;
    Ok(Json(DocumentView::new(folded, &state)))
}

impl DocumentView {
    pub(crate) fn new(folded: DocumentState, state: &AppState) -> Self {
        Self {
            id: folded.document.id,
            status: folded.status(state.auto_approve),
            kind: folded.kind,
            fields: folded.fields,
            version: folded.version,
            document: folded.document,
        }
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
pub(crate) async fn load(state: &AppState, id: DocumentId) -> Result<DocumentState, Problem> {
    let events = state
        .events
        .load(id)
        .await
        .map_err(|err| store_problem(&err))?;
    if events.is_empty() {
        return Err(Problem::not_found(format!("no document with id {id}")));
    }
    DocumentState::from_events(events.iter().map(|recorded| &recorded.event))
        .map_err(|err| Problem::internal(&err))
}

/// The upload is stored and recorded, but nothing will process it. Rather
/// than answer 202 for a document that will sit at `received` forever, the
/// failure is appended to its log and the client gets a 503 naming the id.
async fn not_started(state: &AppState, id: DocumentId, error: &StartError) -> Problem {
    let failed = [DocumentEvent::ProcessingFailed {
        stage: Stage::Ingest,
        reason: error.to_string(),
        retryable: true,
    }];
    let append = state.events.append(id, 1, &failed);
    match state.limits.step("the event store", append).await {
        // Out of time, which `step` has logged.
        Ok(Ok(_)) | Err(_) => {}
        Ok(Err(append)) => {
            tracing::error!(document_id = %id, error = %append, "could not record the failure to start");
        }
    }
    tracing::error!(document_id = %id, %error, "processing not started");
    Problem::new(
        StatusCode::SERVICE_UNAVAILABLE,
        format!("document {id} was stored, but processing could not be started; try again later"),
    )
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

fn too_slow(limit: Duration) -> Problem {
    Problem::new(
        StatusCode::REQUEST_TIMEOUT,
        format!("the file didn't arrive within {} s", limit.as_secs()),
    )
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
