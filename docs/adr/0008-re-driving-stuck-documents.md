# 0008. Re-driving stuck documents

- Status: accepted
- Date: 2026-12-24

## Context

A document can stop moving for good:

| What happened | What the log shows |
|---|---|
| The worker gave up after its last attempt | `ProcessingFailed`, not retryable |
| The API couldn't confirm the start ([ADR 0003](0003-durable-workflow-engine.md)) | `ProcessingFailed` at stage `ingest`, retryable |
| The API died between recording the upload and starting it | nothing after `Uploaded` |
| Restate paused the run after a long outage | nothing after the last step |

There was no way to try again. Repeating the start doesn't work: it is keyed by the document id, so for a day Restate attaches it to the run that already ended.

## Decision

`POST /documents/{id}/reprocess` with `{"requested_by": "…"}` appends a `ReprocessingRequested` event, then starts a new run.

- **The event resets the document.** The fold forgets the kind, fields and failure, so the status is `received` again. The old attempts stay in the log. `Classified` resets the fields too, so two extractions never mix.
- **The idempotency key is `{document id}:{sequence of the request event}`.** It is unique for each re-drive, and the log says which event a run belongs to. The first run keeps the plain document id, so a deploy doesn't change the key of an upload in flight.
- **Only a stuck document can be re-driven.** The first two rows above count at once. For the other two, silence is the only sign, so they count after `DOCFLOW_STUCK_AFTER_SECS` without an event (default 900). Anything else is a 409. `GET /documents/{id}` returns the same answer as `stuck`, with `updated_at`.
- **The event log decides every race.** No lock, and no call to ask Restate what is running:
  - *Two re-drives at once* read the same version, and only one can append after it. The other gets a 409. One that arrives later finds a document that is processing again, also a 409.
  - *The old run is still alive.* "Stuck" can be a wrong guess: a run may be paused, or waiting for a worker. Its next append expects a position the request has taken, so it ends with a terminal error and writes nothing. If it wrote first, the re-drive gets the 409.
  - *An old run that only loads the log after the request* sees the same version as the new run. Whichever appends first carries on, and the other stops.

If the start of a re-drive fails, that is recorded as it is for an upload, and the client gets a 503 and can ask again.

## Alternatives

- **Ask Restate's admin API for the state of the invocation.** It would replace the time limit with a fact. But the API would need access to the admin port, which can also cancel and delete, and the answer could be out of date by the time it is used. The append check would still be needed.
- **Resume or restart the invocation in Restate.** It works for a paused run, not for one that never reached Restate, and it leaves no trace in the document's log.
- **Re-drive automatically.** A sweep could do it, but a document that fails for a lasting reason would then cost a model call each time. A person decides for now.

## Consequences

- A wrong guess can cost one extra model call. It can't corrupt the result.
- A finished document can't be re-extracted, for instance with a better model. That would discard reviews, so it needs its own decision.
- **Deploy the worker before the API.** A worker from before this change can't read the new event, and ends the run with an error.
- `requested_by` is a label, like `reviewer`, until there is authentication.
- Finding stuck documents still means knowing their ids. Listing them by status is on the roadmap.
- A paused invocation stays in Restate's list after a re-drive. Resuming it is harmless.
