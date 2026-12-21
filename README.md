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
| [`docflow-extract`](crates/docflow-extract) | Page classification and field extraction with a vision-language model: the `Extractor` trait, an OpenAI-compatible client for vLLM with JSON-schema guided decoding, per-kind schemas generated from Rust types, and a deterministic fake. |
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

## Point it at a model

Extraction talks to any OpenAI-compatible server that supports `response_format: json_schema`. [vLLM](https://docs.vllm.ai) is the target: it constrains generation to the schema (guided decoding), so the output always parses. It isn't wired into the upload flow yet (Day 4), but it can be run on its own:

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

`make check` runs the same formatting, lint and test steps as CI. `make integration` runs the tests that need Postgres and MinIO (CI runs them in a separate job).

## Data

docflow is developed and evaluated on public datasets ([CORD](https://github.com/clovaai/cord) receipts, [FUNSD](https://guillaumejaume.github.io/FUNSD/) forms) and synthetic documents marked `SPECIMEN`. It contains no real personal data. The receipts in [`fixtures/receipts`](fixtures/receipts) are generated by [`scripts/make-specimens.py`](scripts/make-specimens.py), with fictional merchants and a SPECIMEN watermark, and each has a JSON label of the expected fields and their positions.

## Licence

MIT
