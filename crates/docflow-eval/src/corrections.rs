//! Turns reviewed documents into labels, so a mistake a person fixed once
//! becomes a test every later model must pass.
//!
//! Only what a person decided counts as truth. Fields nobody reviewed are
//! exported as unverified: they keep table rows lined up but are never
//! scored, or the eval would reward a model for agreeing with an earlier one.
//!
//! Exports hold real document content. Write them outside the repository
//! (`data/` is gitignored) unless every document is synthetic.

use std::fs;
use std::path::Path;

use anyhow::Context;
use docflow_core::events::ReviewDecision;
use docflow_core::{DocumentId, DocumentState, MediaType};
use docflow_extract::PageImage;
use docflow_store::{BlobStore, ContentHash, EventStore};

use crate::label::{EVERYTHING, Label, LabelField};

/// The label for a reviewed document, or `None` if no reviewer changed
/// anything: confirmations alone show the model was right already.
#[must_use]
pub fn label(state: &DocumentState, image: String) -> Option<Label> {
    let changed = state.fields.values().any(|field| {
        matches!(
            field.review,
            Some(ReviewDecision::Corrected { .. } | ReviewDecision::Rejected { .. })
        )
    });
    if !changed {
        return None;
    }
    let fields = state.fields.values().map(|field| {
        let read = &field.extracted;
        // The text the model read is evidence for its own value, not for the
        // one the reviewer put in its place.
        let (value, raw_text) = match &field.review {
            Some(ReviewDecision::Corrected { value }) => (Some(value.clone()), String::new()),
            Some(ReviewDecision::Rejected { .. }) => (None, String::new()),
            Some(ReviewDecision::Confirmed) | None => {
                (Some(read.value.clone()), read.raw_text.clone())
            }
        };
        LabelField {
            name: read.name.clone(),
            value,
            raw_text,
            evidence: read.evidence.clone(),
            verified: field.review.is_some(),
        }
    });
    Some(Label {
        specimen: false,
        image,
        kind: state.kind?,
        fields: fields.collect(),
        // Reviewers settle what the model found. Nobody checked whether it
        // missed something, so a new field is not held against a model.
        unlabelled: vec![EVERYTHING.into()],
    })
}

/// Writes a label and its page image to `dir` for each corrected document in
/// `ids`. Returns how many were written.
pub async fn export(
    events: &dyn EventStore,
    blobs: &dyn BlobStore,
    ids: &[DocumentId],
    dir: &Path,
) -> anyhow::Result<usize> {
    fs::create_dir_all(dir).with_context(|| format!("can't create {}", dir.display()))?;
    let mut written = 0;
    for id in ids {
        let stream = events.load(*id).await?;
        let state = DocumentState::from_events(stream.iter().map(|recorded| &recorded.event))
            .with_context(|| format!("document {id}"))?;
        let hash = ContentHash::from_hex(&state.document.sha256)
            .with_context(|| format!("document {id} has a bad hash"))?;
        let bytes = blobs
            .get(hash)
            .await?
            .with_context(|| format!("the stored file of document {id} is missing"))?;
        let page = PageImage::new(bytes).with_context(|| format!("document {id}"))?;
        let extension = match page.media_type() {
            MediaType::Jpeg => "jpg",
            MediaType::Png | MediaType::Pdf => "png",
        };
        let image = format!("{id}.{extension}");
        let Some(label) = label(&state, image.clone()) else {
            continue;
        };
        fs::write(dir.join(image), page.bytes())?;
        let json = serde_json::to_string_pretty(&label)?;
        fs::write(dir.join(format!("{id}.json")), json + "\n")?;
        written += 1;
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use docflow_core::events::DocumentEvent;
    use docflow_core::{Confidence, Document, DocumentKind, ExtractedField, FieldValue};
    use docflow_store::{InMemoryBlobStore, InMemoryEventStore};

    use super::*;
    use crate::label::load_dir;
    use crate::score::{Outcome, score};

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nSPECIMEN";

    fn field(name: &str, value: &str) -> ExtractedField {
        ExtractedField {
            name: name.into(),
            value: FieldValue::Text(value.into()),
            raw_text: value.into(),
            confidence: Confidence::new(0.6).unwrap(),
            evidence: vec![],
        }
    }

    async fn reviewed(
        events: &InMemoryEventStore,
        blobs: &InMemoryBlobStore,
        reviews: Vec<(&str, ReviewDecision)>,
    ) -> DocumentId {
        let id = DocumentId::new();
        let hash = ContentHash::of(PNG);
        blobs.put(hash, PNG.into(), "image/png").await.unwrap();
        let mut log = vec![
            DocumentEvent::Uploaded {
                document: Document {
                    id,
                    filename: "specimen.png".into(),
                    content_type: "image/png".into(),
                    sha256: hash.to_hex(),
                    size_bytes: 1,
                    uploaded_at: Utc::now(),
                },
            },
            DocumentEvent::Classified {
                kind: DocumentKind::Receipt,
                confidence: Confidence::new(0.9).unwrap(),
                model: "m".into(),
            },
        ];
        log.extend(["merchant", "currency", "date", "total"].map(|name| {
            DocumentEvent::FieldExtracted {
                field: field(name, "read"),
                model: "m".into(),
            }
        }));
        log.push(DocumentEvent::ExtractionCompleted);
        log.extend(
            reviews
                .into_iter()
                .map(|(name, review)| DocumentEvent::FieldReviewed {
                    field_name: name.into(),
                    review,
                    reviewer: "kenneth".into(),
                }),
        );
        events.append(id, 0, &log).await.unwrap();
        id
    }

    #[tokio::test]
    async fn corrections_round_trip_into_cases_that_score_only_reviewed_fields() {
        let (events, blobs) = <(InMemoryEventStore, InMemoryBlobStore)>::default();
        let corrected = ReviewDecision::Corrected {
            value: FieldValue::Text("right".into()),
        };
        let rejected = ReviewDecision::Rejected {
            reason: "not on the page".into(),
        };
        let fixed = reviewed(
            &events,
            &blobs,
            vec![
                ("merchant", corrected),
                ("date", rejected),
                ("currency", ReviewDecision::Confirmed),
            ],
        )
        .await;
        let confirmed = reviewed(&events, &blobs, vec![("total", ReviewDecision::Confirmed)]).await;
        let dir = tempfile::tempdir().unwrap();

        let written = export(&events, &blobs, &[fixed, confirmed], dir.path())
            .await
            .unwrap();

        assert_eq!(written, 1, "nothing to learn from a confirmation alone");
        let cases = load_dir(dir.path()).unwrap();
        assert_eq!(cases[0].id, fixed.to_string());
        assert!(!cases[0].label.specimen);
        // The model that made the mistakes makes them again, reads `total`
        // differently and finds something new. Neither of those is scored.
        let again = [
            field("merchant", "read"),
            field("currency", "read"),
            field("date", "read"),
            field("total", "changed"),
            field("line_items[0].amount", "new"),
        ];
        let outcomes: Vec<_> = score(&cases[0].label, &again)
            .into_iter()
            .map(|s| (s.name, s.outcome))
            .collect();
        assert_eq!(
            outcomes,
            [
                ("currency".into(), Outcome::Correct),
                ("date".into(), Outcome::Spurious),
                ("merchant".into(), Outcome::Wrong),
            ]
        );
    }
}
