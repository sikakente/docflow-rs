# 0003. Durable workflow engine for processing

- Status: accepted
- Date: 2026-12-17 (accepted 2026-12-20, implemented in `docflow-worker`)

## Context

Chaining steps with queues and functions (upload, then a notification, then a queue, then a worker) spreads the control flow across infrastructure config. Common failure modes: a worker catches an exception and returns success so the queue never retries; error notifications routed to the success topic; a database commit that happens before a failed queue send.

## Decision

Use [Restate](https://restate.dev) for durable execution. The processing workflow is ordinary Rust code. Each step's result is journaled, so on a crash or retry the workflow resumes from the last completed step instead of starting again. Failures surface as `ProcessingFailed` events, then retry with backoff. Terminal failures stop retrying and stay visible.

Alternatives considered:

- **Temporal:** mature, but its Rust SDK is less complete.
- **SQS and Lambda:** what this project is trying to improve on.
- **Postgres job queue (e.g. a `jobs` table with `SKIP LOCKED`):** simple, but retries, timers and step journaling would be hand-built.

## How it is built

- `docflow-worker` is a Restate **service** (`DocumentProcessor`) with one handler, `process_document`, built on `restate-sdk` 0.14. It runs as its own process on port 9080 and is registered with Restate's admin API (`make register`).
- The API appends `Uploaded`, then calls `DocumentProcessor/process_document/send` on Restate's ingress with the document id as the **idempotency key**, so a repeated start attaches to the existing invocation. If the call fails, the API appends `ProcessingFailed` (stage `ingest`, retryable) and answers 503 rather than 202. See [An unconfirmed start](#an-unconfirmed-start).
- Steps, each a `ctx.run`: `load` (fold the stream), `extract` (read the stored page and call the `Extractor`), `record extraction` (`Classified`, `FieldExtracted`…), `reconcile` (pure rules from `docflow-core`, with the clock read inside the step), `complete` (`FieldFlagged`…, `ExtractionCompleted`).
- Page bytes are fetched inside `extract`, so only the extraction is journaled, never megabytes of image.
- The workflow is written against a small `Journal` trait. Restate's `Context` implements it in production; unit tests use a plain implementation, so the same code runs without a server. An integration test runs it against a real Restate server.

### Two kinds of failure

| Failure | Examples | Handling |
|---|---|---|
| Model or input | timeout, HTTP 5xx or 429, malformed or schema-violating output, unsupported file | A journaled value, not an error. The workflow appends `ProcessingFailed`, sleeps durably (`ctx.sleep`, doubling from `DOCFLOW_RETRY_BACKOFF_SECS`) and tries again, up to `DOCFLOW_MAX_ATTEMPTS`. Non-retryable errors, and the last attempt, append `ProcessingFailed` with `retryable: false` and end the invocation with a terminal error. |
| Infrastructure | event store or object storage unreachable | A plain error from the step. Restate retries the step with its own backoff. Nothing is appended, because the store may be what is down. By default Restate 1.8 **pauses** the invocation after 70 attempts, a little over an hour, and someone has to resume it. |

Retrying model failures in workflow code, rather than with a `ctx.run` retry policy, keeps every failed attempt in the document's log and keeps the expected sequence number exact for the next append.

### An unconfirmed start

A call to the ingress that times out may still have been accepted, so "the start failed" is a guess. (Updated 2026-12-23: the first version treated it as a fact, and a document could get stuck.)

- **The API records first.** Its `ProcessingFailed` takes the sequence the worker was going to use. `append_once` steps over start failures and appends after them, because the workflow running proves the guess wrong. The event stays in the log and the first success clears the status.
- **The worker records first.** The API's append conflicts. Nobody else knows the id yet, so the start must have worked, and the API answers 202.
- **Nobody picks it up.** The document shows `failed` at stage `ingest`, and the 503 names its id.

Only the API writes a *retryable* failure at stage `ingest`; the worker's own are terminal. `DocumentEvent::is_start_failure` relies on that, so no new event was needed and old logs read the same.

## Consequences

- One extra service to run (a single binary, in `docker-compose.yml` and in the CI integration job).
- Steps must be idempotent. Every append states the sequence it expects. If a step appended and then crashed before its result was journaled, the replayed append conflicts; `append_once` reloads the stream and treats identical events at that position as its own earlier write. Different events there mean a competing writer, which is a terminal error, except for a failure to start (above).
- A document's invocation is deduplicated by Restate only for its idempotency retention window. Re-running the workflow for an already completed document is harmless anyway: `load` sees `ExtractionCompleted` and returns without doing anything.
- A document left stuck (a terminal failure, or a start that never reached Restate) needs a person to re-drive it, under a new idempotency key. See [ADR 0008](0008-re-driving-stuck-documents.md).
