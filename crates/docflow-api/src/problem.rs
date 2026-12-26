//! Errors as RFC 9457 problem details (`application/problem+json`).
//!
//! Every error response has the same shape, so clients parse one format
//! instead of guessing between plain text and ad-hoc JSON. Problems use the
//! `about:blank` type, whose title is the HTTP status phrase; `detail` says
//! what went wrong for this request, and `request_id` finds it in the logs.

use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub status: StatusCode,
    pub detail: String,
    /// Seconds to wait before trying again, sent as `Retry-After`.
    retry_after: Option<u32>,
}

#[derive(Serialize)]
struct Details<'a> {
    r#type: &'static str,
    title: &'static str,
    status: u16,
    detail: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<&'a str>,
}

impl Problem {
    pub fn new(status: StatusCode, detail: impl Into<String>) -> Self {
        Self {
            status,
            detail: detail.into(),
            retry_after: None,
        }
    }

    #[must_use]
    pub fn retry_after(mut self, seconds: u32) -> Self {
        self.retry_after = Some(seconds);
        self
    }

    pub fn bad_request(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, detail)
    }

    pub fn not_found(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, detail)
    }

    /// For dependency failures. The cause is logged here, with the full error,
    /// and the client gets a stable message without internal details.
    pub fn unavailable(what: &str, cause: &dyn std::error::Error) -> Self {
        tracing::error!(error = %cause, "{what} unavailable");
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("{what} is unavailable, try again later"),
        )
    }

    /// For states that should be impossible (a corrupt stream, a conflict on a
    /// brand-new id). Logged loudly, never presented as success.
    pub fn internal(cause: &dyn std::error::Error) -> Self {
        tracing::error!(error = %cause, "internal error");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "an internal error occurred",
        )
    }

    fn details<'a>(&'a self, request_id: Option<&'a str>) -> Json<Details<'a>> {
        Json(Details {
            r#type: "about:blank",
            title: self.status.canonical_reason().unwrap_or("Error"),
            status: self.status.as_u16(),
            detail: &self.detail,
            request_id,
        })
    }

    /// Rewrites the body of `response`, which this problem produced, to
    /// include the request's id. Handlers don't know the id, so the
    /// middleware that assigns it does this on the way out.
    pub(crate) fn name_request(&self, response: &mut Response, request_id: &str) {
        let body = self.details(Some(request_id)).into_response().into_body();
        *response.body_mut() = body;
        // The length of the old body. The server works out the new one.
        response.headers_mut().remove(header::CONTENT_LENGTH);
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        let mut response = (self.status, self.details(None)).into_response();
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
        if let Some(seconds) = self.retry_after {
            headers.insert(header::RETRY_AFTER, seconds.into());
        }
        response.extensions_mut().insert(self);
        response
    }
}
