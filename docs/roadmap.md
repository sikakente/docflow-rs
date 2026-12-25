# Roadmap

Built as one reviewable PR per day. Days 1 to 5 are done.

| Day | PR | Scope |
|---|---|---|
| 1 ✅ | Scaffold workspace and domain model | Cargo workspace, `docflow-core` domain types and event-sourced state, health endpoints, CI (fmt, clippy, tests, gitleaks, image build), Docker, local stack, ADRs |
| 2 ✅ | Ingest documents | `docflow-store` crate: Postgres event store (sqlx migrations, optimistic concurrency, append-only trigger) and SHA-256 content-addressed S3/MinIO storage. `POST /documents` with type sniffing and size limit, `GET /documents/{id}` returning folded state, problem+json errors, readiness checks, integration job in CI. See [ADR 0005](adr/0005-event-and-object-storage.md) |
| 3 ✅ | Extract with a vision-language model | `docflow-extract` crate: `Extractor` trait, OpenAI-compatible client for vLLM with JSON-schema guided decoding, receipt and form schemas generated with `schemars`, typed and validated values (dates, money in minor units, boxes, confidence), retryable errors for bad model output, deterministic fake, synthetic SPECIMEN receipt fixtures with labels, `extract` example. See [ADR 0004](adr/0004-single-pass-vlm-extraction.md) |
| 4 ✅ | Durable processing and review | `docflow-worker` crate: Restate service with journaled steps (load, extract, record, reconcile, complete), replay-safe appends, `ProcessingFailed` on every failed attempt with durable backoff and a terminal stop. Receipt reconciliation rules in `docflow-core` (line items sum to total, no future dates, ISO 4217 currency) that flag fields with `FieldFlagged`. Upload starts the workflow through Restate's ingress; `POST /documents/{id}/fields/{name}/review` records confirm, correct or reject. Restate in Docker Compose and the CI integration job, with an end-to-end test. See [ADR 0003](adr/0003-durable-workflow-engine.md) |
| 5 ✅ | Evals and observability | `docflow-eval` CLI: per-field precision, recall and exact match with line-item alignment, document accuracy, calibration and auto-approve threshold analysis, Markdown and JSON reports, a CORD loader, and export of reviewer corrections as labelled pages. A deterministic CI eval job gated on a committed baseline. `docflow-telemetry`: OpenTelemetry traces over OTLP across the API, workflow steps and model calls, with GenAI attributes and per-document latency, and an optional Jaeger service. See [ADR 0006](adr/0006-evals.md), [ADR 0007](adr/0007-tracing.md) and the [evals guide](evals.md) |

## Later

- A results table from a real model, on the fixtures and CORD, with an auto-approve threshold chosen from it (`make eval-model`; it needs a GPU)
- MCP server so agents can search processed documents
- Kubernetes manifests next to [vllm-on-k8s](https://github.com/sikakente/vllm-on-k8s)
- Review UI
- PDF rendering to page images, and multi-page documents (the extractor reads one page image at a time)
- Invoice and letter schemas (both are classified as `unknown` until then)
- Reuse earlier results when identical bytes are uploaded again (storage is already deduplicated)
- Sweep for objects left without an `Uploaded` event after a failed append
- Stream snapshots, if streams grow long enough for folding to cost
- An endpoint to re-drive a stuck document (a terminal failure, or an upload whose processing never started)
- Authenticate reviewers; today `reviewer` is a label from the request body
- Measure prompt injection: a set of SPECIMEN pages with hostile text, scored on a real model with and without the rule in the prompt (one page exists, and no model has been run on it)
- Send a page to review when it contains text addressed to the model, whatever its confidence
- Retention and erasure: deleting one document's events, file and Restate journal, which an append-only log makes a design question
- Bring the interactive guide's eval figures up to four pages (it still describes three)
- Scheduled evals against a GPU endpoint, and confidence from token log-probabilities
- Let reviewers add a field the model missed
- Invoice reconciliation rules (subtotal plus tax equals total), once invoices have a schema
