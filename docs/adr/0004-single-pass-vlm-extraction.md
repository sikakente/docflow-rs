# 0004. Single-pass VLM classification and extraction

- Status: accepted
- Date: 2026-12-17 (accepted 2026-12-19)

## Context

A classic pipeline classifies each page with one model, then sends supported pages to an OCR or query service with field-specific questions, then normalises the answers with per-field formatters. That is three systems to operate and tune, and context is lost between them.

## Decision

Send the page image to a vision-language model once, with a JSON schema for the expected output (document kind, fields, raw text, bounding boxes, confidence). Use guided decoding in vLLM so the output always parses. Schemas are generated from Rust types with `schemars`, so code and prompt cannot drift apart.

Models are reached through an OpenAI-compatible API behind an `Extractor` trait, so a self-hosted model (vLLM on Kubernetes) and a hosted API are interchangeable, and tests use a deterministic fake.

### Implementation (Day 3)

The `docflow-extract` crate holds the `Extractor` trait, the vLLM client and the schemas.

- **One tagged answer per page.** The model returns `{"kind": "receipt" | "form" | "unknown", "confidence", "fields"}`. Without a hint the schema offers every kind (`oneOf`); with a hint it is narrowed to that kind, so guided decoding can't pick another. Invoices and letters have no schema yet: a hint for them fails with a non-retryable `UnsupportedKind`, and without a hint the model can only call them `unknown`, which goes to review.
- **Verbatim text plus a normalised value.** Every value comes back as `text` (exactly as printed) and `value` in a fixed format: `YYYY-MM-DD` dates, plain decimals, ISO 4217 codes, each with a regex in the schema. The model does the fuzzy reading ("19/12/2026", "£ 12.30"); Rust parses strictly and never guesses a format. The raw text is kept as evidence, so a reviewer can see when the two disagree. Amounts become integer minor units using the currency's ISO exponent (JPY 0, KWD 3), without floating point, and a value that would need rounding is rejected. An amount with no currency stays a plain number rather than being given one.
- **Schema descriptions are the field prompt.** Doc comments on the Rust types become schema descriptions, and the schema is both enforced and included in the prompt. The system prompt holds only the general rules.
- **Boxes are fractions of the page.** The model is asked for coordinates relative to the page size, measured from the top-left, which is what `BoundingBox` stores. One page image at a time, so every box is on page 1 of that image.
- **Bad output is a typed, retryable error.** Text that isn't JSON, or stops at `max_tokens`, is `MalformedOutput`. JSON of the wrong shape, or with values that break a rule (confidence above 1, a box off the page, 30 February), is `SchemaViolation`. Both carry the raw output for debugging (logged only with `DOCFLOW_LOG_DOCUMENT_CONTENT=true`), and `ExtractError::to_event` turns any error into `ProcessingFailed { stage: extraction, retryable }`. Timeouts, connection failures, `408`, `429` and `5xx` are retryable; other `4xx` (bad key, bad request) are not, because retrying repeats them.
- **Text on the page is data** (added 2026-12-25). The system prompt tells the model not to act on instructions printed on a document. A prompt can't guarantee that, so the [threat model](../threat-model.md) lists what holds when a model obeys anyway.
- **Labels for later evals.** `fixtures/receipts` holds generated SPECIMEN receipts with labels in the same field names (`merchant`, `line_items[0].amount`, `total` …). A test checks that a perfect model answer parses into exactly the label.

## Consequences

- Fewer moving parts and one prompt per document kind.
- Model-reported confidence is not well calibrated. `docflow-eval` measures accuracy per field and shows which auto-approve threshold the data supports ([ADR 0006](0006-evals.md)).
- Bounding boxes from VLMs can be approximate. They are evidence for reviewers, not exact coordinates. Some models (Qwen2.5-VL among them) are trained to give absolute pixel coordinates; if a model ignores the instruction to use fractions, its boxes fail validation and the page is retried, then reviewed. An eval against a real model will show whether a per-model conversion is needed.
- Requests use temperature 0, so retrying malformed output may reproduce it. The workflow must cap attempts (Day 4).
- A page with many line items needs many output tokens. Output cut off at `max_tokens` is rejected rather than partially accepted.
