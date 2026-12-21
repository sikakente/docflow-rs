# Roadmap

Built as one reviewable PR per day.

| Day | PR | Scope |
|---|---|---|
| 1 | Scaffold workspace and domain model | Cargo workspace, `docflow-core` domain types and event-sourced state, health endpoints, CI (fmt, clippy, tests, gitleaks, image build), Docker, local stack, ADRs |
| 2 | Ingest documents | `docflow-store` crate: Postgres event store (sqlx migrations, optimistic concurrency, append-only trigger) and SHA-256 content-addressed S3/MinIO storage. `POST /documents` with type sniffing and size limit, `GET /documents/{id}` returning folded state, problem+json errors, readiness checks, integration job in CI. See [ADR 0005](adr/0005-event-and-object-storage.md) |
| 3 | Extract with a vision-language model | `docflow-extract` crate: `Extractor` trait, OpenAI-compatible client for vLLM with JSON-schema guided decoding, receipt and form schemas generated with `schemars`, typed and validated values (dates, money in minor units, boxes, confidence), retryable errors for bad model output, deterministic fake, synthetic SPECIMEN receipt fixtures with labels, `extract` example. See [ADR 0004](adr/0004-single-pass-vlm-extraction.md) |
| 4 | Durable processing and review | Restate workflow (classify, extract, reconcile) with retries and failure events, reconciliation rules and auto-approve threshold, review endpoint |
| 5 | Evals and observability | `docflow-eval` CLI with field-level precision, recall and exact-match on labelled fixtures, eval job in CI, OpenTelemetry tracing |

## Later

- MCP server so agents can search processed documents
- Kubernetes manifests next to [vllm-on-k8s](https://github.com/sikakente/vllm-on-k8s)
- Review UI
- PDF rendering to page images, and multi-page documents (the extractor reads one page image at a time)
- Invoice and letter schemas (both are classified as `unknown` until then)
- Reuse earlier results when identical bytes are uploaded again (storage is already deduplicated)
- Sweep for objects left without an `Uploaded` event after a failed append
- Stream snapshots, if streams grow long enough for folding to cost
