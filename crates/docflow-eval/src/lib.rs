//! Evals for docflow: how good is an extractor, and is it getting worse?
//!
//! An eval runs any [`docflow_extract::Extractor`] over labelled pages and
//! scores what comes back:
//!
//! - [`label`]: labelled pages on disk (`fixtures/receipts`, or corrections
//!   exported from review), and [`cord`] for a local copy of the public CORD
//!   dataset.
//! - [`score`]: compares one extraction with its label, field by field.
//! - [`calibration`]: whether a confidence of 0.9 means right 90% of the
//!   time, and which auto-approve threshold the data supports.
//! - [`report`]: the results as JSON and Markdown.
//! - [`baseline`]: the regression gate CI runs.
//! - [`replay`]: a deterministic extractor that replays recorded model
//!   answers, so the gate needs no GPU.
//! - [`corrections`]: turns reviewed documents into new labels.

pub mod baseline;
pub mod calibration;
pub mod cord;
pub mod corrections;
pub mod label;
pub mod replay;
pub mod report;
pub mod run;
pub mod score;

pub use label::{Case, Label, LabelField};
pub use report::Report;
pub use run::evaluate;
