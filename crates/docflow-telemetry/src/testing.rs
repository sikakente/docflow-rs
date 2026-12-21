//! Captures spans in memory, so tests can check what would be exported.

use std::sync::OnceLock;

use opentelemetry::Value;
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider, SpanData};
use tracing::Dispatch;
use tracing::subscriber::DefaultGuard;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::{EnvFilter, Layer};

/// Records spans made on the current thread until dropped.
pub struct Capture {
    exporter: InMemorySpanExporter,
    _provider: SdkTracerProvider,
    _guard: DefaultGuard,
}

impl Capture {
    #[must_use]
    pub fn start() -> Self {
        // With exactly one subscriber alive, tracing asks only the current
        // thread's when it first meets a span. If that thread is another
        // test's, the span is cached as disabled for everyone. A second
        // subscriber that never goes away avoids the shortcut.
        static SECOND: OnceLock<Dispatch> = OnceLock::new();
        SECOND.get_or_init(|| Dispatch::new(tracing_subscriber::registry()));

        let exporter = InMemorySpanExporter::default();
        let provider = SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build();
        // Logs are filtered next to spans, as in production, but go nowhere.
        let logs = tracing_subscriber::fmt::layer()
            .with_writer(std::io::sink)
            .with_filter(EnvFilter::new("info"));
        let subscriber = tracing_subscriber::registry()
            .with(logs)
            .with(crate::spans(&provider));
        Self {
            exporter,
            _provider: provider,
            _guard: tracing::subscriber::set_default(subscriber),
        }
    }

    /// The finished span called `name`. Panics if there isn't one.
    #[must_use]
    #[expect(clippy::missing_panics_doc, reason = "for tests, documented above")]
    pub fn span(&self, name: &str) -> SpanData {
        let spans = self.exporter.get_finished_spans().unwrap_or_default();
        let names: Vec<_> = spans.iter().map(|span| span.name.to_string()).collect();
        spans
            .into_iter()
            .find(|span| span.name == name)
            .unwrap_or_else(|| panic!("no span `{name}` in {names:?}"))
    }
}

/// An integer attribute. `None` if it is missing or not an integer: the
/// bridge turns `u64` into text, which is easy to do by accident.
#[must_use]
pub fn integer(span: &SpanData, key: &str) -> Option<i64> {
    let attribute = span.attributes.iter().find(|a| a.key.as_str() == key)?;
    match attribute.value {
        Value::I64(value) => Some(value),
        _ => None,
    }
}

/// An attribute as text, or `None` if the span doesn't have it.
#[must_use]
pub fn attribute(span: &SpanData, key: &str) -> Option<String> {
    span.attributes
        .iter()
        .find(|attribute| attribute.key.as_str() == key)
        .map(|attribute| attribute.value.as_str().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Libraries ask `enabled!` before building costly log lines. The answer
    /// for the check must not leak into the next span.
    #[test]
    fn a_level_check_does_not_drop_the_next_span() {
        let capture = Capture::start();
        for name in ["first", "second"] {
            let _ = tracing::enabled!(tracing::Level::TRACE);
            drop(tracing::info_span!("work", otel.name = name));
        }
        let _ = (capture.span("first"), capture.span("second"));
    }
}
