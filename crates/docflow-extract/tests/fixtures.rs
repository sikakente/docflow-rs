//! The SPECIMEN receipts in `fixtures/receipts` and their labels.
//!
//! `docflow-eval` scores extractors against these labels, so they must stay valid
//! and use the same field names the extractor produces.

use std::fs;
use std::path::PathBuf;

use docflow_core::{BoundingBox, DocumentKind, FieldValue};
use docflow_extract::PageImage;
use docflow_extract::schema::parse_page;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Label {
    specimen: bool,
    image: String,
    kind: DocumentKind,
    fields: Vec<LabelField>,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct LabelField {
    name: String,
    value: FieldValue,
    raw_text: String,
    evidence: Vec<BoundingBox>,
}

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/receipts")
}

fn labels() -> Vec<Label> {
    let mut paths: Vec<_> = fs::read_dir(fixtures())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    paths
        .iter()
        .map(|path| serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap())
        .collect()
}

#[test]
fn every_label_is_a_specimen_with_a_readable_image_and_valid_boxes() {
    let labels = labels();
    assert!(labels.len() >= 2, "expected at least two fixtures");
    for label in labels {
        assert!(
            label.specimen,
            "{} must be marked as a specimen",
            label.image
        );
        assert_eq!(label.kind, DocumentKind::Receipt);
        let bytes = fs::read(fixtures().join(&label.image)).unwrap();
        PageImage::new(bytes).unwrap();
        for field in &label.fields {
            for evidence in &field.evidence {
                evidence.validate().unwrap();
            }
        }
        for required in ["merchant", "date", "total", "line_items[0].description"] {
            assert!(
                label.fields.iter().any(|f| f.name == required),
                "{} has no {required}",
                label.image
            );
        }
    }
}

/// A perfect model answer for specimen 001 parses into exactly the labelled
/// fields: same names, typed values, raw text and boxes.
#[test]
fn a_perfect_model_answer_matches_the_label() {
    let output = include_str!("../../../fixtures/model-outputs/specimen-receipt-001.json");
    let extraction = parse_page(output, Some(DocumentKind::Receipt), "test-model".into()).unwrap();
    let label = labels().remove(0);
    assert_eq!(label.image, "specimen-receipt-001.png");

    let extracted: Vec<LabelField> = extraction
        .fields
        .into_iter()
        .map(|f| LabelField {
            name: f.name,
            value: f.value,
            raw_text: f.raw_text,
            evidence: f.evidence,
        })
        .collect();
    assert_eq!(extracted, label.fields);
}
