# 0001. Record architecture decisions

- Status: accepted
- Date: 2026-12-17

## Context

Decisions in this project (event sourcing, the workflow engine, the model strategy) are not obvious from the code. Reviewers and future contributors need to know why, not only what.

## Decision

Record significant decisions as short markdown files in `docs/adr`, numbered in order, using: context, decision, consequences. Superseded records stay, marked as superseded.

## Consequences

Each PR that makes a significant choice adds or updates an ADR.
