# 0007. OpenTelemetry traces across the workflow

- Status: accepted
- Date: 2026-12-21

## Context

One upload crosses the API, Restate, the worker and a model server. The event log says what happened to a document, but not where the time or the tokens went.

## Decision

A small `docflow-telemetry` crate sets up logs and traces for both binaries. Traces go out over OTLP (HTTP) and are configured only by the standard `OTEL_*` variables.

- **Off by default.** The specification defaults to exporting to localhost. Here, setting `OTEL_EXPORTER_OTLP_ENDPOINT` turns tracing on, so a laptop without a collector logs no export errors. An unsupported protocol (gRPC) is refused at startup rather than dropping spans quietly.
- **One trace per document.** The API sends a W3C `traceparent` header to Restate's ingress. Restate keeps it with the invocation, and the worker continues the trace from it. The end-to-end test checks this against a real Restate server.
- **Steps are spans, replays are not.** A step's span starts inside the journaled closure, so a replayed step, which does no work, leaves no span. If Restate suspends or retries an invocation, each run gets its own `process_document` span in the same trace.
- **Model calls follow the GenAI semantic conventions** (`gen_ai.request.model`, `gen_ai.usage.input_tokens`, …). Tokens are recorded even when the answer is rejected, because they were still paid for.
- **No document content in traces.** Only spans are exported, not log events, which can quote rejected model output when `DOCFLOW_LOG_DOCUMENT_CONTENT` is on. Errors are recorded as a type (`timeout`, `503`), not a message.

`docflow.document.latency_ms` on `process_document` runs from upload to a settled result, including queueing and backoff: what a user waits, not just model time.

## Consequences

- The GenAI conventions are still marked as in development, so attribute names may change.
- `gen_ai.provider.name` is always `vllm`, even if another OpenAI-compatible server stands in.
- `tracing-subscriber` can carry a stale filter result into the next span when a library calls `enabled!` ([`docflow-telemetry`](../../crates/docflow-telemetry/src/lib.rs) explains it). Our span filter is therefore checked for every span instead of cached. A test covers it.
- `tracing-opentelemetry` exports `u64` fields as strings and a field recorded twice as two attributes. Counts are recorded once, as `i64`.
- Traces only. Metrics such as queue depth would need a second signal.
