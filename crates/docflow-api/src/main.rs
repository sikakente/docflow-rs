use std::sync::Arc;

use anyhow::Context;
use docflow_api::AppState;
use docflow_api::config::Config;
use docflow_api::limits::Limits;
use docflow_api::processing::RestateIngress;
use docflow_store::{PgEventStore, PgUploadKeys, S3BlobStore};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let config = Config::from_env()?;
    let _telemetry =
        docflow_telemetry::init("docflow-api", config.log_format, "info,tower_http=debug")?;
    tracing::debug!(?config, "configuration loaded");

    let events = PgEventStore::connect(&config.database_url)
        .await
        .context("failed to connect to Postgres (DATABASE_URL)")?;
    // Migrations are additive and guarded by an advisory lock, so every
    // replica can run them at startup without a separate migration job.
    events
        .migrate()
        .await
        .context("failed to run database migrations")?;
    let blobs = S3BlobStore::from_env(config.s3_endpoint.as_deref(), &config.s3_bucket).await;

    let state = AppState {
        upload_keys: Arc::new(PgUploadKeys::new(events.pool().clone())),
        events: Arc::new(events),
        blobs: Arc::new(blobs),
        processing: Arc::new(RestateIngress::new(&config.restate_ingress_url)?),
        max_upload_bytes: config.max_upload_bytes,
        auto_approve: config.auto_approve,
        limits: Limits::new(
            config.max_concurrent_uploads,
            config.upload_timeout,
            config.request_timeout,
        ),
    };

    let listener = tokio::net::TcpListener::bind(config.bind_addr)
        .await
        .with_context(|| format!("failed to bind {}", config.bind_addr))?;
    tracing::info!(addr = %config.bind_addr, "docflow-api listening");

    axum::serve(listener, docflow_api::app(state))
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("server error")
}

/// Waits for Ctrl+C or SIGTERM so in-flight requests finish before exit, which
/// matters when Kubernetes rolls a pod.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
    tracing::info!("shutting down");
}
