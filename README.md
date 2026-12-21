# docflow-rs

Intelligent document processing in Rust. Upload a scanned receipt, invoice or form and get back typed, validated fields, each linked to the place on the page it came from, with a human review step for anything the model isn't sure about.

> **Status:** under active development. Built in daily PRs. See the [roadmap](docs/roadmap.md).

## Why this exists

Most document pipelines are a classifier, an OCR service, some regex and a queue holding it together. They are hard to debug: a job says "completed" while a page quietly failed, and no one can say why a value was extracted.

docflow takes a different approach:

| Problem | How docflow handles it |
|---|---|
| Separate classifier, OCR and field queries | One vision-language model pass returns the document type **and** the fields as schema-validated JSON |
| "Where did this value come from?" | Every field keeps its raw text, confidence and bounding boxes on the page |
| Status columns that lie | State is a fold over an append-only event log. Failures are events, never swallowed |
| Lost messages and silent retries | A durable workflow engine checkpoints each step and retries with backoff |
| "Is the model getting better or worse?" | An eval harness runs against labelled public data in CI. Reviewer corrections become new test cases |
| Vendor lock-in | Models are served by vLLM through an OpenAI-compatible API. Swap models without code changes |

## Architecture

```mermaid
flowchart LR
    client[Client / review UI] --> api[docflow-api<br/>axum]
    api --> s3[(Object storage<br/>S3 / MinIO)]
    api --> pg[(Postgres<br/>event log)]
    api --> wf[Durable workflow<br/>Restate]
    wf --> vlm[VLM on vLLM<br/>Kubernetes]
    wf --> rules[Validate and<br/>reconcile]
    rules --> pg
```

More detail in [docs/architecture.md](docs/architecture.md). Design decisions are recorded in [docs/adr](docs/adr).

## Workspace

| Crate | Purpose |
|---|---|
| [`docflow-core`](crates/docflow-core) | Domain model: documents, extracted fields with evidence, the event log and state derived from it. No I/O. |
| [`docflow-store`](crates/docflow-store) | Postgres event store and SHA-256 content-addressed object storage (S3 / MinIO), behind traits with in-memory fakes. |
| [`docflow-api`](crates/docflow-api) | HTTP API (axum). |

## Run it locally

Requires Rust (stable) and Docker.

```sh
make env     # .env with generated local passwords
make up      # Postgres and MinIO, creates the bucket
make run     # API on http://localhost:8080, runs migrations on startup
curl localhost:8080/readyz
```

Upload a PNG, JPEG or PDF and read its state back:

```sh
curl -F file=@receipt.png localhost:8080/documents
# 202 {"id":"…","sha256":"…","deduplicated":false}
curl localhost:8080/documents/<id>
# {"id":"…","status":"received","version":1,"fields":{},…}
```

Errors are [RFC 9457](https://www.rfc-editor.org/rfc/rfc9457) `application/problem+json`.

`make check` runs the same formatting, lint and test steps as CI. `make integration` runs the tests that need Postgres and MinIO (CI runs them in a separate job).

## Data

docflow is developed and evaluated on public datasets ([CORD](https://github.com/clovaai/cord) receipts, [FUNSD](https://guillaumejaume.github.io/FUNSD/) forms) and synthetic documents marked `SPECIMEN`. It contains no real personal data.

## Licence

MIT
