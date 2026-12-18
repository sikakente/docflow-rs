# 0004. Single-pass VLM classification and extraction

- Status: proposed (implemented on Day 3)
- Date: 2026-12-17

## Context

A classic pipeline classifies each page with one model, then sends supported pages to an OCR or query service with field-specific questions, then normalises the answers with per-field formatters. That is three systems to operate and tune, and context is lost between them.

## Decision

Send the page image to a vision-language model once, with a JSON schema for the expected output (document kind, fields, raw text, bounding boxes, confidence). Use guided decoding in vLLM so the output always parses. Schemas are generated from Rust types with `schemars`, so code and prompt cannot drift apart.

Models are reached through an OpenAI-compatible API behind an `Extractor` trait, so a self-hosted model (vLLM on Kubernetes) and a hosted API are interchangeable, and tests use a deterministic fake.

## Consequences

- Fewer moving parts and one prompt per document kind.
- Model-reported confidence is not well calibrated. The eval harness (Day 5) measures accuracy per field and sets auto-approve thresholds from data.
- Bounding boxes from VLMs can be approximate. They are evidence for reviewers, not exact coordinates.
