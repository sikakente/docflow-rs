//! A deterministic extractor for the CI gate.
//!
//! Recorded model answers go through the same parser as live ones, then into
//! a [`FakeExtractor`]. So the gate can't say anything about a model, but it
//! does catch a change to the schema, the normaliser or the scorer that makes
//! the same answers score differently.

use std::path::Path;

use anyhow::Context;
use docflow_core::{Confidence, DocumentKind};
use docflow_extract::schema::parse_page;
use docflow_extract::{Extraction, FakeExtractor};

use crate::label::Case;

/// The model name on replayed extractions.
pub const MODEL: &str = "replay";

/// Loads `<case id>.json` from `dir` for every case. A case without a
/// recording is an error, not an empty answer.
pub fn extractor(dir: &Path, cases: &[Case]) -> anyhow::Result<FakeExtractor> {
    let mut fake = FakeExtractor::new(Extraction {
        kind: DocumentKind::Unknown,
        confidence: Confidence::new(0.0)?,
        fields: vec![],
        model: MODEL.into(),
    });
    for case in cases {
        let path = dir.join(format!("{}.json", case.id));
        let answer = std::fs::read_to_string(&path)
            .with_context(|| format!("no recorded answer at {}", path.display()))?;
        let extraction =
            parse_page(&answer, None, MODEL.into()).with_context(|| path.display().to_string())?;
        fake = fake.with_page(&case.page, extraction);
    }
    Ok(fake)
}
