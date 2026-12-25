//! Logs and traces for the docflow binaries.
//!
//! Logs always go to stdout. Traces are off until the standard OpenTelemetry
//! variables name a collector (`OTEL_EXPORTER_OTLP_ENDPOINT`), and then spans
//! go there over OTLP. Everything else is standard too: `OTEL_SERVICE_NAME`,
//! `OTEL_EXPORTER_OTLP_HEADERS`, `OTEL_TRACES_SAMPLER` and so on.
//!
//! One document crosses two processes with Restate in between, so the trace
//! is carried in a W3C `traceparent` header: [`trace_headers`] writes it and
//! [`continue_trace`] picks it up.
//!
//! Only spans are exported, never log events. Logs can be told to quote
//! model output, which is document content, and traces often go to another system with other
//! people reading them. Span attributes hold ids, counts and model names.

mod config;
#[cfg(feature = "testing")]
pub mod testing;

use std::collections::HashMap;

use anyhow::Context as _;
use opentelemetry::propagation::TextMapPropagator;
use opentelemetry::trace::{TraceContextExt, TracerProvider as _};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::trace::SdkTracerProvider;
use tracing::{Level, Metadata, Span, Subscriber};
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::filter::dynamic_filter_fn;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFormat {
    /// Human-readable, for local development.
    Pretty,
    /// One JSON object per line, for log shipping.
    Json,
}

/// Sends the last spans when dropped. Keep it alive until the process ends.
#[derive(Debug)]
#[must_use = "dropping this stops tracing"]
pub struct Guard(Option<SdkTracerProvider>);

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(provider) = &self.0
            && let Err(error) = provider.shutdown()
        {
            tracing::warn!(%error, "could not send the last spans");
        }
    }
}

/// Sets up logging, and tracing if a collector is configured. Call once, at
/// startup. `log_filter` applies when `RUST_LOG` isn't set.
pub fn init(service: &str, format: LogFormat, log_filter: &str) -> anyhow::Result<Guard> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(log_filter));
    let logs = tracing_subscriber::fmt::layer();
    let logs = match format {
        LogFormat::Json => logs.json().with_filter(filter).boxed(),
        LogFormat::Pretty => logs.with_filter(filter).boxed(),
    };
    let provider = if config::enabled(|key| std::env::var(key).ok())? {
        Some(provider(service)?)
    } else {
        None
    };
    tracing_subscriber::registry()
        .with(logs)
        .with(provider.as_ref().map(spans))
        .init();
    Ok(Guard(provider))
}

fn provider(service: &str) -> anyhow::Result<SdkTracerProvider> {
    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .build()
        .context("could not set up the OTLP exporter (OTEL_EXPORTER_OTLP_*)")?;
    // The builder reads OTEL_SERVICE_NAME and OTEL_RESOURCE_ATTRIBUTES. Our
    // name is only a default for when neither sets one.
    let mut resource = Resource::builder().build();
    let named = resource
        .get(&"service.name".into())
        .is_some_and(|name| !name.as_str().starts_with("unknown_service"));
    if !named {
        resource = Resource::builder()
            .with_service_name(service.to_owned())
            .build();
    }
    Ok(SdkTracerProvider::builder()
        .with_resource(resource)
        .with_batch_exporter(exporter)
        .build())
}

/// The layer that turns our spans into OpenTelemetry spans. It has its own
/// filter, so `RUST_LOG=warn` quiets the logs without losing traces.
fn spans<S>(provider: &SdkTracerProvider) -> impl Layer<S> + use<S>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    tracing_opentelemetry::layer()
        .with_tracer(provider.tracer("docflow"))
        .with_location(false)
        .with_threads(false)
        .with_target(false)
        .with_tracked_inactivity(false)
        // Dynamic, though the answer never changes. With a cacheable filter,
        // tracing skips the check for spans that are always on, and the layer
        // then reuses whatever the last `enabled!` in some library left
        // behind. Spans went missing at random.
        .with_filter(dynamic_filter_fn(|metadata, _| exported(metadata)))
}

/// Our own spans only: libraries (Restate's SDK among them) have spans too,
/// and would add noise and broken parent links.
fn exported(metadata: &Metadata<'_>) -> bool {
    metadata.is_span()
        && metadata.target().starts_with("docflow")
        && *metadata.level() <= Level::INFO
}

/// Headers that carry the current span to another process. Empty when tracing
/// is off.
#[must_use]
pub fn trace_headers() -> HashMap<String, String> {
    let mut headers = HashMap::new();
    let context = Span::current().context();
    if context.span().span_context().is_valid() {
        TraceContextPropagator::new().inject_context(&context, &mut headers);
    }
    headers
}

/// Makes `span` a child of the trace in the caller's headers, if there is one.
/// Call it before entering the span.
pub fn continue_trace<'h>(span: &Span, header: impl Fn(&str) -> Option<&'h str>) {
    let headers: HashMap<_, _> = ["traceparent", "tracestate"]
        .into_iter()
        .filter_map(|name| Some((name.to_owned(), header(name)?.to_owned())))
        .collect();
    let context = TraceContextPropagator::new()
        .extract_with_context(&opentelemetry::Context::new(), &headers);
    if context.span().span_context().is_valid() {
        // Fails only when tracing is off, and then there is nothing to link.
        let _ = span.set_parent(context);
    }
}

/// Marks a span as failed. `kind` is a short, fixed name such as `timeout`,
/// never a message: messages can quote documents.
pub fn record_error(span: &Span, kind: &str) {
    span.record("otel.status_code", "error");
    span.record("error.type", kind);
}
