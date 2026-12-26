# docflow-rs

[![ci](https://github.com/sikakente/docflow-rs/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/sikakente/docflow-rs/actions/workflows/ci.yml)
[![licence: MIT](https://img.shields.io/badge/licence-MIT-blue.svg)](LICENSE)

Intelligent document processing in Rust. Upload a scanned receipt, invoice or form and get back typed, validated fields, each linked to the place on the page it came from, with a human review step for anything the model isn't sure about.

> **Status:** the pipeline works end to end: ingest, extraction, durable processing, review, evals and tracing. It has not been measured against a real model yet; see [Results](#results). Built in five daily PRs: [roadmap](docs/roadmap.md).

## Why this exists

Most document pipelines are a classifier, an OCR service, some regex and a queue holding it together. They are hard to debug: a job says "completed" while a page quietly failed, and no one can say why a value was extracted.

docflow takes a different approach:

| Problem | How docflow handles it |
|---|---|
| Separate classifier, OCR and field queries | One vision-language model pass returns the document type **and** the fields as schema-validated JSON |
| "Where did this value come from?" | Every field keeps its raw text, confidence and bounding boxes on the page |
| Status columns that lie | State is a fold over an append-only event log. Failures are events, never swallowed |
| Lost messages and silent retries | A durable workflow engine checkpoints each step and retries with backoff |
| "Is the model getting better or worse?" | An eval harness scores any model field by field on labelled data, and CI fails if the pipeline regresses. Reviewer corrections become new test cases |
| "Why did this one take a minute?" | One OpenTelemetry trace per document, from upload through each step to the model call and its tokens |
| Vendor lock-in | Models are served by vLLM through an OpenAI-compatible API. Swap models without code changes |

## Architecture

```mermaid
flowchart LR
    client[Client] -->|upload, read, review| api[docflow-api<br/>axum]
    api --> s3[(Object storage<br/>S3 / MinIO)]
    api --> pg[(Postgres<br/>event log)]
    api -->|start| restate[Restate<br/>durable execution]
    restate --> worker[docflow-worker<br/>load, extract, reconcile]
    worker --> s3
    worker --> pg
    worker -->|page image + JSON schema| vlm[VLM on vLLM]
    pg -->|reviewer corrections| eval[docflow-eval]
    vlm -.-> eval
    eval -.->|threshold| worker
    api -.->|OTLP traces| otel[Jaeger or any<br/>OTel collector]
    worker -.-> otel
```

New here? The [interactive guide](docs/guide) walks through the system, the code and the setup, with no Rust needed to start.

More detail in [docs/architecture.md](docs/architecture.md). Design decisions are recorded in [docs/adr](docs/adr).

## Workspace

| Crate | Purpose |
|---|---|
| [`docflow-core`](crates/docflow-core) | Domain model: documents, extracted fields with evidence, the event log and state derived from it, reconciliation rules and review checks. No I/O. |
| [`docflow-store`](crates/docflow-store) | Postgres event store and SHA-256 content-addressed object storage (S3 / MinIO), behind traits with in-memory fakes. |
| [`docflow-extract`](crates/docflow-extract) | Page classification and field extraction with a vision-language model: the `Extractor` trait, an OpenAI-compatible client for vLLM with JSON-schema guided decoding, per-kind schemas generated from Rust types, and a deterministic fake. |
| [`docflow-worker`](crates/docflow-worker) | Durable processing: a Restate service that loads, extracts, reconciles and records each upload, with replay-safe appends, retries with backoff and terminal failures that stay visible. |
| [`docflow-eval`](crates/docflow-eval) | Scores extractors against labelled pages: per-field precision, recall and exact match, calibration, a baseline gate for CI, and export of reviewer corrections as new labels. |
| [`docflow-telemetry`](crates/docflow-telemetry) | Logs and OpenTelemetry traces for the binaries, and trace propagation through Restate. |
| [`docflow-api`](crates/docflow-api) | HTTP API (axum): upload (which starts processing), read state, review fields. |

## Run it locally

Requires Rust (stable) and Docker.

```sh
make env       # .env with generated local passwords
make up        # Postgres, MinIO and Restate; creates the bucket
make run       # API on http://localhost:8080, runs migrations on startup
make worker    # in another terminal: the worker on :9080 (needs a model server, below)
make register  # tell Restate where the worker is
curl localhost:8080/readyz
```

Upload a PNG or JPEG and read its state back. The upload starts processing in the worker; poll until it settles:

```sh
curl -F file=@fixtures/receipts/specimen-receipt-001.png localhost:8080/documents
# 202 {"id":"…","sha256":"…","deduplicated":false}
curl localhost:8080/documents/<id>
# {"id":"…","status":"needs_review","pending_fields":["date"],"version":…,"fields":{…},…}
```

To make an upload safe to send again after a timeout or a 503, add a key of your choice. The same key and file always give the same document ([ADR 0009](docs/adr/0009-idempotent-uploads.md)):

```sh
curl -F file=@fixtures/receipts/specimen-receipt-001.png -H 'Idempotency-Key: my-upload-1' localhost:8080/documents
```

At most `DOCFLOW_MAX_CONCURRENT_UPLOADS` (default 16) uploads run at once; more get a 503 with `Retry-After`. A file has to arrive within `DOCFLOW_UPLOAD_TIMEOUT_SECS` (60), and other requests are given up on after `DOCFLOW_REQUEST_TIMEOUT_SECS` (30).

Statuses are `received`, `classified`, `needs_review` (with `pending_fields`), `ready`, and `failed` (with `stage`, `reason` and whether the worker is still retrying). A field needs review when its confidence is below `DOCFLOW_AUTO_APPROVE_CONFIDENCE` or a reconciliation rule flagged it (for receipts: line items must add up to the total, the date can't be in the future, the currency must be ISO 4217). Settle one:

```sh
curl -X POST localhost:8080/documents/<id>/fields/total/review \
  -H 'content-type: application/json' \
  -d '{"reviewer":"kenneth","decision":"corrected","value":{"type":"money","value":{"amount_minor":775,"currency":"GBP"}}}'
# also: {"decision":"confirmed"} or {"decision":"rejected","reason":"…"}; add "expected_version" to refuse stale reviews
```

Restate's UI at http://localhost:9070 shows each invocation, its journaled steps and any retries.

Errors are [RFC 9457](https://www.rfc-editor.org/rfc/rfc9457) `application/problem+json`. Every response has an `x-request-id`, which is also in the error body and on the request's log lines. Send your own and it is kept.

## Point it at a model

Extraction talks to any OpenAI-compatible server that supports `response_format: json_schema`. [vLLM](https://docs.vllm.ai) is the target: it constrains generation to the schema (guided decoding), so the output always parses. The worker reads the same `VLM_*` settings. Extraction can also be run on its own:

```sh
export VLM_BASE_URL=http://localhost:8000/v1
export VLM_MODEL=Qwen/Qwen2.5-VL-7B-Instruct
cargo run -p docflow-extract --example extract -- fixtures/receipts/specimen-receipt-001.png
cargo run -p docflow-extract --example extract -- page.png --kind receipt   # skip classification
```

The result is JSON: the kind, its confidence, and each field with a typed value, the raw text and bounding boxes. A failure prints the `ProcessingFailed` event it would record, including whether a retry could help.

**Local vLLM** (needs an NVIDIA GPU with about 24 GB for a 7B model):

```sh
vllm serve Qwen/Qwen2.5-VL-7B-Instruct --max-model-len 16384
# or: docker run --gpus all -p 8000:8000 vllm/vllm-openai --model Qwen/Qwen2.5-VL-7B-Instruct --max-model-len 16384
```

**vLLM on Kubernetes** with [vllm-on-k8s](https://github.com/sikakente/vllm-on-k8s): deploy a vision model there, then port-forward its service and use the served model name:

```sh
kubectl port-forward svc/<vllm-service> 8000:8000
export VLM_BASE_URL=http://localhost:8000/v1 VLM_MODEL=<served-model-name>
```

Set `VLM_API_KEY` if the server was started with `--api-key`. `VLM_TIMEOUT_SECS` (default 120), `VLM_CONNECT_TIMEOUT_SECS` (5) and `VLM_MAX_TOKENS` (4096) are optional. Any other OpenAI-compatible endpoint with structured outputs works the same way. See [ADR 0004](docs/adr/0004-single-pass-vlm-extraction.md).

`make check` runs the same formatting, lint, test and eval steps as CI. `make integration` runs the tests that need Postgres, MinIO and Restate, including an end-to-end upload, process and review (CI runs them in a separate job). Worker retries are set with `DOCFLOW_MAX_ATTEMPTS` (default 3) and `DOCFLOW_RETRY_BACKOFF_SECS` (5, doubling); see [ADR 0003](docs/adr/0003-durable-workflow-engine.md).

## Evals

```sh
make eval          # recorded answers against the committed baseline, as CI does
make eval-model    # the model at VLM_BASE_URL; fills in the table below
make corrections   # turn reviewer corrections into labelled pages
```

The report covers per-field precision, recall and exact match, accuracy by confidence bucket, and which auto-approve threshold the data supports. The CI gate uses hand-written answers with deliberate mistakes: it catches regressions in the schema, parsing and scoring, and says nothing about how good a model is. How to read the numbers and run on CORD: [docs/evals.md](docs/evals.md).

### Results

<!-- eval-results:start -->
**No real-model results yet.** No GPU endpoint was available while this was built, so there are no numbers to show. This section is a placeholder: `make eval-model` replaces it with the measured table.
<!-- eval-results:end -->

## Traces

```sh
make traces        # starts Jaeger; then set OTEL_EXPORTER_OTLP_ENDPOINT in .env
```

Each document is one trace: the upload, every workflow step and the model call with its token counts, plus the time from upload to result. Tracing is off unless `OTEL_EXPORTER_OTLP_ENDPOINT` is set, works with any collector that accepts OTLP over HTTP, and never includes document content. See [ADR 0007](docs/adr/0007-tracing.md).

## What I'd do next

1. **Measure a real model.** Run Qwen2.5-VL on CORD, publish the table, and replace the default auto-approve threshold of 0.9 with one the data supports. Everything else here is easier to argue for with that number.
2. **Render PDFs to page images.** Most business documents are multi-page PDFs, and the extractor reads one image today.
3. **Give reviewers a UI** that shows each value next to its box on the page. The API and the evidence are already there.
4. **Authenticate reviewers.** A correction becomes both a booked value and a test case, so who made it matters.
5. **Deploy it** with Kubernetes manifests next to [vllm-on-k8s](https://github.com/sikakente/vllm-on-k8s), and an MCP server so agents can query processed documents.

The full list is in the [roadmap](docs/roadmap.md#later).

## Data

docflow is developed and evaluated on public datasets ([CORD](https://github.com/clovaai/cord) receipts, [FUNSD](https://guillaumejaume.github.io/FUNSD/) forms) and synthetic documents marked `SPECIMEN`. It contains no real personal data. The receipts in [`fixtures/receipts`](fixtures/receipts) are generated by [`scripts/make-specimens.py`](scripts/make-specimens.py), with fictional merchants and a SPECIMEN watermark, and each has a JSON label of the expected fields and their positions.

## Licence

MIT
