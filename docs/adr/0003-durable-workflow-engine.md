# 0003. Durable workflow engine for processing

- Status: proposed (implemented on Day 4)
- Date: 2026-12-17

## Context

Chaining steps with queues and functions (upload, then a notification, then a queue, then a worker) spreads the control flow across infrastructure config. Common failure modes: a worker catches an exception and returns success so the queue never retries; error notifications routed to the success topic; a database commit that happens before a failed queue send.

## Decision

Use [Restate](https://restate.dev) for durable execution. The processing workflow is ordinary Rust code. Each step's result is journaled, so on a crash or retry the workflow resumes from the last completed step instead of starting again. Failures surface as `ProcessingFailed` events, then retry with backoff. Terminal failures stop retrying and stay visible.

Alternatives considered:

- **Temporal:** mature, but its Rust SDK is less complete.
- **SQS and Lambda:** what this project is trying to improve on.
- **Postgres job queue (e.g. a `jobs` table with `SKIP LOCKED`):** simple, but retries, timers and step journaling would be hand-built.

## Consequences

- One extra service to run (a single binary, in `docker-compose.yml` from Day 4).
- Steps must be idempotent. Event appends use expected sequence numbers, so a replayed step cannot double-write.
