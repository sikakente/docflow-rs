//! Limits on what one request, or many at once, can hold on to.
//!
//! - Uploads are held in memory, so only so many run at a time. The rest are
//!   turned away before their body is read.
//! - A client has to finish sending its file in time, or a few slow ones
//!   could hold every upload slot.
//! - Nothing waits for ever on a dependency that has stopped answering.
//!
//! An upload that has been received is also carried through when the client
//! goes away. Handlers are otherwise dropped at whatever line they are
//! waiting on, which could be after `Uploaded` is recorded and before
//! processing starts.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::Response;
use tokio::sync::Semaphore;
use tokio::time::timeout;
use tracing::Instrument;

use crate::problem::Problem;
use crate::state::AppState;

/// What a client is told to wait before trying a full server again.
const RETRY_AFTER_SECS: u32 = 1;

#[derive(Debug, Clone)]
pub struct Limits {
    /// How long a client may take to send its file.
    pub upload_timeout: Duration,
    /// How long any other request may take, and each storage step of an upload.
    pub request_timeout: Duration,
    upload_slots: Arc<Semaphore>,
}

impl Limits {
    #[must_use]
    pub fn new(
        max_concurrent_uploads: usize,
        upload_timeout: Duration,
        request_timeout: Duration,
    ) -> Self {
        Self {
            upload_timeout,
            request_timeout,
            upload_slots: Arc::new(Semaphore::new(max_concurrent_uploads)),
        }
    }

    /// Runs one step of an upload against a dependency. Steps are limited one
    /// by one, not together, so an upload is never cut off between two of them.
    pub(crate) async fn step<T>(
        &self,
        what: &str,
        step: impl Future<Output = T>,
    ) -> Result<T, Problem> {
        timeout(self.request_timeout, step)
            .await
            .map_err(|elapsed| Problem::unavailable(what, &elapsed))
    }
}

/// Middleware for uploads: takes a slot or answers 503, then runs the handler
/// in a task of its own, so that it finishes even if the client disconnects.
///
/// The slot belongs to the task. It is the task that holds the file in memory,
/// and it can outlive the connection.
pub async fn admit_upload(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, Problem> {
    let Ok(slot) = state.limits.upload_slots.clone().try_acquire_owned() else {
        tracing::warn!("upload turned away: every slot is taken");
        return Err(Problem::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "too many uploads at once, try again shortly",
        )
        .retry_after(RETRY_AFTER_SECS));
    };
    let handler = async move {
        let response = next.run(request).await;
        drop(slot);
        response
    };
    tokio::spawn(handler.in_current_span())
        .await
        .map_err(|panicked| Problem::internal(&panicked))
}

/// Middleware for everything else: gives up after `request_timeout`.
pub async fn deadline(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, Problem> {
    let limit = state.limits.request_timeout;
    timeout(limit, next.run(request)).await.map_err(|_| {
        tracing::error!(?limit, "request timed out");
        // Dropping a write halfway doesn't say whether it was committed.
        Problem::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "the request took too long and was given up on; \
             if it was a change, check whether it was made before sending it again",
        )
    })
}
