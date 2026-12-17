# 0002. Event-sourced document state

- Status: accepted
- Date: 2026-12-17

## Context

Document pipelines usually keep a mutable status column per job. Different workers update it at different times, so the status can say "completed" while one page or field has failed. It is also hard to answer "why does this field have this value?" after a reviewer has changed it.

## Decision

Every change to a document is an immutable `DocumentEvent` appended to a per-document stream. `DocumentState` is a pure fold over the stream, and `status()` is derived from it:

- A `ProcessingFailed` event makes the status `Failed`, whatever happened before it.
- Any later successful event clears the failure, so a successful retry moves the document on.
- Re-extracting a field drops any earlier review of that field.

Appends carry the expected sequence number. A unique `(document_id, sequence)` constraint rejects concurrent writers.

## Consequences

- Full audit trail and replay for free.
- Status rules live in one tested function, not across workers.
- Reads must fold the stream. Streams are short (tens of events), so this is cheap. Snapshots can be added if that changes.
- Event schemas need care when they change. Events are versioned by adding variants, not editing existing ones.
