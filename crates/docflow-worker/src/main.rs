use std::sync::Arc;

use anyhow::Context;
use docflow_extract::{VlmConfig, VlmExtractor};
use docflow_store::{PgEventStore, S3BlobStore};
use docflow_telemetry::LogFormat;
use docflow_worker::config::WorkerConfig;
use docflow_worker::{DocumentProcessor, Processor};
use restate_sdk::prelude::{Endpoint, HttpServer};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _telemetry = docflow_telemetry::init("docflow-worker", LogFormat::Pretty, "info")?;
    let config = WorkerConfig::from_env()?;
    let vlm = VlmConfig::from_env()?;
    tracing::debug!(?config, ?vlm, "configuration loaded");

    if config.log_content {
        tracing::warn!("DOCFLOW_LOG_DOCUMENT_CONTENT is on: logs will hold document content");
    }

    let events = PgEventStore::connect(&config.database_url)
        .await
        .context("failed to connect to Postgres (DATABASE_URL)")?;
    // Same additive, lock-guarded migrations as the API, so either can start first.
    events
        .migrate()
        .await
        .context("failed to run database migrations")?;
    let blobs = S3BlobStore::from_env(config.s3_endpoint.as_deref(), &config.s3_bucket).await;

    let processor = Processor {
        events: Arc::new(events),
        blobs: Arc::new(blobs),
        extractor: Arc::new(VlmExtractor::new(vlm)?),
        reconcile: config.reconcile,
        retry: config.retry,
        log_content: config.log_content,
    };
    let endpoint = Endpoint::builder()
        .bind(DocumentProcessor::new(processor))
        .build();
    let listener = tokio::net::TcpListener::bind(config.bind_addr)
        .await
        .with_context(|| format!("failed to bind {}", config.bind_addr))?;
    tracing::info!(addr = %config.bind_addr, "docflow-worker listening for Restate");
    HttpServer::new(endpoint)
        .serve_with_cancel(listener, shutdown_signal())
        .await;
    Ok(())
}

/// Ctrl+C or SIGTERM. The SDK's own `serve` only listens for Ctrl+C, and
/// Kubernetes stops pods with SIGTERM. Restate retries anything cut off.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
