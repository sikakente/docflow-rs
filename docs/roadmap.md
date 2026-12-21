# Roadmap

Built as one reviewable PR per day.

| Day | PR | Scope |
|---|---|---|
| 1 | Scaffold workspace and domain model | Cargo workspace, `docflow-core` domain types and event-sourced state, health endpoints, CI (fmt, clippy, tests, gitleaks, image build), Docker, local stack, ADRs |
| 2 | Ingest documents | `docflow-store` crate: Postgres event store (sqlx migrations, optimistic concurrency, append-only trigger) and SHA-256 content-addressed S3/MinIO storage. `POST /documents` with type sniffing and size limit, `GET /documents/{id}` returning folded state, problem+json errors, readiness checks, integration job in CI. See [ADR 0005](adr/0005-event-and-object-storage.md) |
| 3 | Extract with a vision-language model | `Extractor` trait, OpenAI-compatible client for vLLM with JSON-schema guided decoding, per-kind schemas generated with `schemars`, deterministic fake extractor for tests |
| 4 | Durable processing and review | Restate workflow (classify, extract, reconcile) with retries and failure events, reconciliation rules and auto-approve threshold, review endpoint |
| 5 | Evals and observability | `docflow-eval` CLI with field-level precision, recall and exact-match on labelled fixtures, eval job in CI, OpenTelemetry tracing |

## Later

- MCP server so agents can search processed documents
- Kubernetes manifests next to [vllm-on-k8s](https://github.com/sikakente/vllm-on-k8s)
- Review UI
- PDF rendering to page images
- Reuse earlier results when identical bytes are uploaded again (storage is already deduplicated)
- Sweep for objects left without an `Uploaded` event after a failed append
- Stream snapshots, if streams grow long enough for folding to cost
