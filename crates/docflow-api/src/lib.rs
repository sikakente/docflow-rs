//! HTTP API for docflow.
//!
//! Upload documents, read their state folded from the event log, and probe
//! health. Processing and review routes arrive in later PRs (see
//! `docs/roadmap.md`).

pub mod config;
pub mod documents;
pub mod problem;
pub mod routes;
pub mod state;

use axum::Router;
use tower_http::trace::TraceLayer;

pub use state::AppState;

/// Builds the application router. Kept separate from `main` so tests can drive
/// it in-process, with in-memory stores, without opening a socket.
pub fn app(state: AppState) -> Router {
    routes::router(state).layer(TraceLayer::new_for_http())
}

#[cfg(test)]
mod tests;
