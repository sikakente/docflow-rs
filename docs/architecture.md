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

    C->>A: POST /documents (file, optional Idempotency-Key)
    A->>S: put object (keyed by SHA-256)
    A->>E: append Uploaded
    A->>W: process_document/send (idempotency key = id)
    A-->>C: 202 Accepted + document id
    W->>E: load stream
    W->>S: get page bytes
    W->>M: classify + extract (JSON schema)
    M-->>W: kind, fields, boxes, confidence
    alt model or input failure
        W->>E: append ProcessingFailed
        W->>W: durable sleep, then retry (or stop if terminal)
    end
    W->>E: append Classified, FieldExtracted…
    W->>W: reconcile (cross-field rules)
    W->>E: append FieldFlagged…, ExtractionCompleted
    C->>A: GET /documents/{id}
    A->>E: read stream, fold to state
    A-->>C: status + fields + evidence
    C->>A: POST /documents/{id}/fields/{name}/review
    A->>E: append FieldReviewed (expected version)
```

## Principles

1. **The event log is the source of truth.** `docflow-core::state::DocumentState` is a pure fold over `DocumentEvent`s. Status is derived, never stored. See [ADR 0002](adr/0002-event-sourced-document-state.md).
2. **Failures are data.** A failed step appends `ProcessingFailed`. A later successful event clears it. Nothing is caught and returned as success.
3. **Evidence or it didn't happen.** Every `ExtractedField` carries `raw_text`, `confidence` and `evidence` bounding boxes.
4. **Typed values early.** Dates and money are parsed at extraction time (money in minor units), so rules compare values, not strings.
5. **Core has no I/O.** `docflow-core` depends on nothing that touches the network or disk, so the domain rules are fast to test. Storage lives in `docflow-store`, behind traits the API depends on.
6. **Bytes before events.** An upload is written to object storage before `Uploaded` is appended, so an event never points at a missing file.
7. **Every step is replay-safe.** The worker journals each step's result in Restate, and every append states the sequence it expects, so a replay never writes twice. See [ADR 0003](adr/0003-durable-workflow-engine.md).
8. **Rules flag, they don't fail.** Reconciliation (line items sum to the total, the date isn't in the future, the currency is ISO 4217) marks fields for review with `FieldFlagged`. A broken rule doesn't fail the document; a person settles it.

## Limits

- **Uploads are held in memory**, so only so many run at once. The rest get a 503 before their body is read.
- **An upload that has been received is finished**, even if the client disconnects. It runs in a task of its own, so it can't stop between recording the document and starting it.
- **Nothing waits for ever.** Each storage step of an upload has its own time limit, so a slow one gives a 503 and not a cut at a random point. Other requests have one limit for the whole request.
- **Repeating an upload is safe** with an `Idempotency-Key`. See [ADR 0009](adr/0009-idempotent-uploads.md).

A client that is slow to send its *headers* isn't limited: axum's server has no setting for it, so that is left to the proxy in front.

## Review

A field needs review when its confidence is below `DOCFLOW_AUTO_APPROVE_CONFIDENCE` or a rule flagged it. `POST /documents/{id}/fields/{name}/review` records a decision as `FieldReviewed`:

- `confirmed`: the extracted value stands.
- `corrected`: a new typed value, which must keep the field's type (a date stays a date) and use an ISO 4217 currency.
- `rejected`: the value is wrong and there is no right one, with a reason.

Reviews are only accepted once extraction has completed. An optional `expected_version` refuses the review if the document changed since the reviewer loaded it. When no field is pending, the status is `ready`.

## Evals

```mermaid
flowchart LR
    labels[Labelled pages<br/>SPECIMEN, CORD] --> eval[docflow-eval]
    review[FieldReviewed<br/>corrections] -->|export-corrections| labels
    replay[Recorded answers<br/>CI] --> eval
    vlm[Live model<br/>vLLM] --> eval
    eval --> report[Report: scores,<br/>calibration, threshold]
    eval --> gate{Below<br/>baseline?}
    gate -->|yes| fail[CI fails]
```

`docflow-eval` scores any `Extractor` field by field. CI replays recorded answers and fails if exact match drops. A live model is scored by hand with `make eval-model`. Reviewer corrections come back as new labels. See the [evals guide](evals.md) and [ADR 0006](adr/0006-evals.md).

## Tracing

With `OTEL_EXPORTER_OTLP_ENDPOINT` set, each document is one trace across both processes:

```
POST /documents                       docflow-api
└─ start processing                   docflow-api, sends traceparent through Restate
   └─ process_document                docflow-worker: attempts, latency from upload
      ├─ load
      ├─ extract
      │  └─ chat <model>              gen_ai.* attributes: model, input and output tokens
      ├─ record extraction
      ├─ reconcile
      └─ complete
```

Spans carry ids, counts and error types, never document content. See [ADR 0007](adr/0007-tracing.md).

## Components

| Component | Choice | Why |
|---|---|---|
| API | axum + tokio | Mature, tower middleware, good tracing support |
| Storage | S3 (MinIO locally) | Content-addressed by SHA-256, so duplicate uploads are free. See [ADR 0005](adr/0005-event-and-object-storage.md) |
| Event log | Postgres | One append-only `events` table with a unique `(document_id, sequence)` for optimistic concurrency. See [ADR 0005](adr/0005-event-and-object-storage.md) |
| Workflow | Restate (`docflow-worker`) | Durable execution with a Rust SDK: journaled steps, durable timers for backoff, idempotent invocations. See [ADR 0003](adr/0003-durable-workflow-engine.md) |
| Model serving | vLLM on Kubernetes | OpenAI-compatible API with guided JSON decoding. See [ADR 0004](adr/0004-single-pass-vlm-extraction.md) |
| Evals | `docflow-eval` | Field-level scores against labelled pages, with a baseline gate in CI. See [ADR 0006](adr/0006-evals.md) |
| Telemetry | OpenTelemetry (`docflow-telemetry`) | One trace per document across the API, workflow and model calls, with GenAI attributes for tokens. Off by default. See [ADR 0007](adr/0007-tracing.md) |
