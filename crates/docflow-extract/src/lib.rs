//! Page classification and field extraction for docflow.
//!
//! One vision-language model call per page returns the document kind and its
//! fields, as JSON constrained by a schema (ADR 0004). The pieces:
//!
//! - [`Extractor`]: the trait the workflow in `docflow-worker` depends on. Given a page
//!   image and an optional kind hint, it returns an [`Extraction`] or a typed
//!   [`ExtractError`] that says whether a retry could help.
//! - [`schema`]: the per-kind output types. The JSON schema sent to the model
//!   is generated from them, so the prompt and the parser can't drift apart.
//! - [`VlmExtractor`]: an OpenAI-compatible client for vLLM (or any server that
//!   speaks chat completions with `response_format: json_schema`).
//! - [`FakeExtractor`]: a deterministic stand-in for tests.
//!
//! Nothing here writes events. The caller turns an [`Extraction`] or an
//! [`ExtractError`] into events, so a failure is recorded, never swallowed.

pub mod client;
pub mod config;
pub mod error;
pub mod extractor;
pub mod fake;
mod normalise;
pub mod schema;

pub use client::VlmExtractor;
pub use config::{ConfigError, VlmConfig};
pub use error::ExtractError;
pub use extractor::{Extraction, Extractor, PageImage};
pub use fake::FakeExtractor;
