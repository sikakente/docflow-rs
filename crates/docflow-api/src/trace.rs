//! One span per request, named by OpenTelemetry's HTTP conventions.

use std::time::Duration;

use axum::extract::MatchedPath;
use axum::http::{Request, Response};
use docflow_telemetry::{continue_trace, record_error};
use tracing::Span;
use tracing::field::Empty;

use crate::request_id::RequestId;

/// The span for a request, continuing the caller's trace if it sent one. Named
/// by route (`GET /documents/{id}`), not by path, so requests group together.
pub fn request_span<B>(request: &Request<B>) -> Span {
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map_or("unmatched", MatchedPath::as_str);
    // Probes arrive every few seconds and would bury everything else.
    if matches!(route, "/healthz" | "/readyz") {
        return Span::none();
    }
    let request_id = request
        .extensions()
        .get::<RequestId>()
        .map_or("", RequestId::as_str);
    let span = tracing::info_span!(
        "request",
        otel.name = format!("{} {route}", request.method()),
        otel.kind = "server",
        otel.status_code = Empty,
        "error.type" = Empty,
        http.request.method = %request.method(),
        http.route = route,
        http.response.status_code = Empty,
        document.id = Empty,
        request_id,
    );
    continue_trace(&span, |name| request.headers().get(name)?.to_str().ok());
    span
}

pub fn on_response<B>(response: &Response<B>, latency: Duration, span: &Span) {
    let status = response.status();
    span.record("http.response.status_code", i64::from(status.as_u16()));
    // A 4xx is the caller's mistake; the server did its job.
    if status.is_server_error() {
        record_error(span, status.as_str());
    }
    tracing::debug!(%status, ?latency, "request finished");
}
