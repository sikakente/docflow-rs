# 0005. Event and object storage layout

- Status: accepted
- Date: 2026-12-18

## Context

[ADR 0002](0002-event-sourced-document-state.md) decides that document state is a fold over an append-only event stream with optimistic concurrency. It leaves open how events and uploaded files are stored, how the two stay consistent, and what happens when ingest fails before a stream exists.

## Decision

**A separate `docflow-store` crate** holds the `EventStore` and `BlobStore` traits, the Postgres and S3 implementations and in-memory fakes. `docflow-core` stays free of I/O, and `docflow-api` depends on the traits, so handlers are unit-tested without Docker. Modules inside `docflow-api` were considered, but the Day 4 workflow worker also needs the stores and shouldn't depend on the HTTP crate.

**Events.** One `events` table: `document_id`, `sequence`, `event_type`, `payload jsonb`, `recorded_at`, with `UNIQUE (document_id, sequence)`.

- `append(document_id, expected_sequence, events)` checks the current sequence inside a transaction and returns `Conflict { expected, actual }` if the stream has moved on. Writers that race past that check hit the unique constraint, which also becomes `Conflict`. The append is atomic.
- `payload` is the whole serde-tagged event. `event_type` repeats the tag so the log can be queried by type without parsing JSON.
- A trigger rejects `UPDATE` and `DELETE`, so "append-only" is enforced by the database, not only by convention.
- `load` checks sequences are contiguous from 1 and fails with `Corrupt` on a gap or an undecodable payload. A stream is never folded with events missing.
- Queries are checked at runtime (`sqlx::query`), not compile time (`sqlx::query!`), so the workspace builds without a database or an offline query cache. Integration tests cover every query.
- Migrations (`sqlx::migrate!`) run at API startup. sqlx holds an advisory lock while migrating, so replicas starting together are safe.

**Objects.** Uploaded bytes are stored at `sha256/<hex>` in one bucket. A put first checks whether the key exists, so identical files are stored once. Two concurrent first uploads may both write the same bytes, which is harmless. MinIO is reached through `S3_ENDPOINT` with path-style addressing. The API never creates buckets; locally `make up` does.

MinIO stopped publishing container images in 2025 (`minio/minio` no longer pulls from Docker Hub). The local stack and CI use `pgsty/minio`, a maintained community build of the same server. The code only speaks the S3 API, so switching to another S3-compatible server (RustFS, SeaweedFS, AWS itself) changes configuration, not code.

**Ingest order.** The object is written before `Uploaded` is appended, so an event never points at a missing object. If the append fails, the object is left without an event, which costs nothing because the next upload of the same bytes reuses it. Each upload gets a new document id even when the bytes are a duplicate; reusing earlier extraction results for identical bytes is a later optimisation.

**Failures before a stream exists.** `ProcessingFailed` needs a stream that starts with `Uploaded`. If object storage or the event store fails during upload, there is no stream to record it in, so the client gets a `503` problem response and the cause is logged. Once `Uploaded` is recorded, every later failure is an event.

**Upload checks.** The file type comes from its leading bytes (PNG, JPEG, PDF). A declared `Content-Type` that contradicts the bytes is rejected with `415`. The size limit is enforced on the file and, with a little room for multipart framing, on the request body.

## Consequences

- Handler tests run in milliseconds against fakes; storage behaviour is tested against real Postgres and MinIO in a separate CI job.
- Orphaned objects are possible but bounded by upload volume and harmless. A sweep can be added if storage cost ever matters.
- No snapshots yet. Streams stay short, so folding on every read is cheap.
- Event schema changes still follow ADR 0002: add variants, don't edit existing ones. `Corrupt` makes a breaking change loud instead of silently wrong.
