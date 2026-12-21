# Architecture

## Request flow

```mermaid
sequenceDiagram
    participant C as Client
    participant A as docflow-api
    participant S as Object storage
    participant E as Event log (Postgres)
    participant W as Workflow (Restate)
    participant M as VLM (vLLM)

    C->>A: POST /documents (file)
    A->>S: put object (keyed by SHA-256)
    A->>E: append Uploaded
    A->>W: start process(document_id)
    A-->>C: 202 Accepted + document id
    W->>M: classify + extract (JSON schema)
    M-->>W: kind, fields, boxes, confidence
    W->>E: append Classified, FieldExtracted…, ExtractionCompleted
    W->>E: append ProcessingFailed (on error, then retry)
    C->>A: GET /documents/{id}
    A->>E: read stream, fold to state
    A-->>C: status + fields + evidence
```

## Principles

1. **The event log is the source of truth.** `docflow-core::state::DocumentState` is a pure fold over `DocumentEvent`s. Status is derived, never stored. See [ADR 0002](adr/0002-event-sourced-document-state.md).
2. **Failures are data.** A failed step appends `ProcessingFailed`. A later successful event clears it. Nothing is caught and returned as success.
3. **Evidence or it didn't happen.** Every `ExtractedField` carries `raw_text`, `confidence` and `evidence` bounding boxes.
4. **Typed values early.** Dates and money are parsed at extraction time (money in minor units), so rules compare values, not strings.
5. **Core has no I/O.** `docflow-core` depends on nothing that touches the network or disk, so the domain rules are fast to test. Storage lives in `docflow-store`, behind traits the API depends on.
6. **Bytes before events.** An upload is written to object storage before `Uploaded` is appended, so an event never points at a missing file.

## Components

| Component | Choice | Why |
|---|---|---|
| API | axum + tokio | Mature, tower middleware, good tracing support |
| Storage | S3 (MinIO locally) | Content-addressed by SHA-256, so duplicate uploads are free. See [ADR 0005](adr/0005-event-and-object-storage.md) |
| Event log | Postgres | One append-only `events` table with a unique `(document_id, sequence)` for optimistic concurrency. See [ADR 0005](adr/0005-event-and-object-storage.md) |
| Workflow | Restate | Durable execution with a Rust SDK. See [ADR 0003](adr/0003-durable-workflow-engine.md) |
| Model serving | vLLM on Kubernetes | OpenAI-compatible API with guided JSON decoding. See [ADR 0004](adr/0004-single-pass-vlm-extraction.md) |
| Telemetry | OpenTelemetry | Traces across API, workflow and model calls, with GenAI attributes for tokens and latency |
