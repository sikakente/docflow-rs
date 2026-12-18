//! HTTP API for docflow.
//!
//! Day 1 exposes liveness and readiness only. Upload, status and review routes
//! arrive in later PRs (see `docs/roadmap.md`).

pub mod config;
pub mod routes;

use axum::Router;
use tower_http::trace::TraceLayer;

/// Builds the application router. Kept separate from `main` so tests can drive
/// it in-process without opening a socket.
pub fn app() -> Router {
    routes::router().layer(TraceLayer::new_for_http())
}
