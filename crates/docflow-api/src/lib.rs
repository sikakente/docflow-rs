//! HTTP API for docflow.
//!
//! Upload documents (which starts processing through Restate), read their
//! state folded from the event log, review extracted fields, and probe health.

pub mod config;
pub mod documents;
pub mod limits;
pub mod problem;
pub mod processing;
pub mod request_id;
pub mod review;
pub mod routes;
pub mod state;
mod trace;

use axum::Router;
use axum::middleware;
use tower_http::trace::TraceLayer;

pub use state::AppState;

/// Builds the application router. Kept separate from `main` so tests can drive
/// it in-process, with in-memory stores, without opening a socket.
pub fn app(state: AppState) -> Router {
    routes::router(state)
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(trace::request_span)
                .on_response(trace::on_response),
        )
        // Outside the trace layer, whose span carries the id.
        .layer(middleware::from_fn(request_id::assign))
}

#[cfg(test)]
mod tests;
