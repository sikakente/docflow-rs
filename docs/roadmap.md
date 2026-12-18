# Roadmap

Built as one reviewable PR per day.

| Day | PR | Scope |
|---|---|---|
| 1 | Scaffold workspace and domain model | Cargo workspace, `docflow-core` domain types and event-sourced state, health endpoints, CI (fmt, clippy, tests, gitleaks, image build), Docker, local stack, ADRs |
| 2 | Ingest documents | `POST /documents` multipart upload to S3/MinIO, Postgres event store with sqlx migrations and optimistic concurrency, `GET /documents/{id}` returning folded state, integration tests against real Postgres in CI |
| 3 | Extract with a vision-language model | `Extractor` trait, OpenAI-compatible client for vLLM with JSON-schema guided decoding, per-kind schemas generated with `schemars`, deterministic fake extractor for tests |
| 4 | Durable processing and review | Restate workflow (classify, extract, reconcile) with retries and failure events, reconciliation rules and auto-approve threshold, review endpoint |
| 5 | Evals and observability | `docflow-eval` CLI with field-level precision, recall and exact-match on labelled fixtures, eval job in CI, OpenTelemetry tracing |

## Later

- MCP server so agents can search processed documents
- Kubernetes manifests next to [vllm-on-k8s](https://github.com/sikakente/vllm-on-k8s)
- Review UI
- PDF rendering to page images
