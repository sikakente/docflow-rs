//! Route definitions.

use axum::extract::{DefaultBodyLimit, State};
use axum::http::{Method, StatusCode, Uri};
use axum::middleware::from_fn_with_state;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Serialize;

use crate::problem::Problem;
use crate::state::AppState;
use crate::{documents, limits, review};

/// Room for multipart boundaries and part headers on top of the file itself,
/// so a file exactly at the limit is still accepted.
const MULTIPART_OVERHEAD_BYTES: usize = 16 * 1024;

#[derive(Debug, Serialize)]
pub struct Health {
    pub status: &'static str,
    pub version: &'static str,
}

#[derive(Debug, Serialize)]
pub struct Readiness {
    pub status: &'static str,
    pub version: &'static str,
    pub checks: Checks,
}

#[derive(Debug, Serialize)]
pub struct Checks {
    pub postgres: &'static str,
    pub object_storage: &'static str,
}

pub fn router(state: AppState) -> Router {
    let body_limit = state
        .max_upload_bytes
        .saturating_add(MULTIPART_OVERHEAD_BYTES);
    Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/documents/{id}", get(documents::get))
        .route("/documents/{id}/fields/{name}/review", post(review::review))
        // Applies to the routes above. Uploads have limits of their own.
        .route_layer(from_fn_with_state(state.clone(), limits::deadline))
        .route(
            "/documents",
            post(documents::upload)
                .layer(DefaultBodyLimit::max(body_limit))
                .layer(from_fn_with_state(state.clone(), limits::admit_upload)),
        )
        .fallback(no_route)
        .method_not_allowed_fallback(no_method)
        .with_state(state)
}

async fn no_route(uri: Uri) -> Problem {
    Problem::not_found(format!("nothing at {}", uri.path()))
}

async fn no_method(method: Method, uri: Uri) -> Problem {
    Problem::new(
        StatusCode::METHOD_NOT_ALLOWED,
        format!("{} doesn't accept {method}", uri.path()),
    )
}

/// Liveness: the process is up. Deliberately checks nothing else, so a
/// database outage doesn't make Kubernetes restart healthy pods.
async fn healthz() -> Json<Health> {
    Json(Health {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
    })
}

/// Readiness: Postgres and the bucket are reachable. Failing checks return 503
/// so the pod is taken out of the load balancer until they recover. Causes are
/// logged, not returned, because this endpoint is often unauthenticated.
async fn readyz(State(state): State<AppState>) -> (StatusCode, Json<Readiness>) {
    let (events, blobs) = tokio::join!(state.events.ping(), state.blobs.ping());
    if let Err(err) = &events {
        tracing::warn!(error = %err, "readiness: postgres check failed");
    }
    if let Err(err) = &blobs {
        tracing::warn!(error = %err, "readiness: object storage check failed");
    }
    let label = |ok: bool| if ok { "ok" } else { "unavailable" };
    let ready = events.is_ok() && blobs.is_ok();
    let body = Readiness {
        status: if ready { "ready" } else { "unavailable" },
        version: env!("CARGO_PKG_VERSION"),
        checks: Checks {
            postgres: label(events.is_ok()),
            object_storage: label(blobs.is_ok()),
        },
    };
    let status = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, Json(body))
}
