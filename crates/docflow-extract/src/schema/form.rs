//! Forms: printed labels and the values filled in next to them (as in FUNSD).

use std::collections::HashMap;

use docflow_core::{ExtractedField, FieldValue};
use schemars::JsonSchema;
use serde::Deserialize;

use super::{Read, Text};
use crate::normalise::{self, Violation};

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FormFields {
    /// Every label on the form with the value filled in for it, in reading order.
    pub pairs: Vec<KeyValue>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KeyValue {
    /// The printed label, e.g. "Date". `value` is the label without trailing colons.
    pub key: Read<Text>,
    /// What is filled in for the label. Empty text if the field is blank.
    pub value: Read<Text>,
}

impl FormFields {
    /// One field per pair, named after its label.
    ///
    /// Labels repeat on real forms ("Signature" twice), and state keys fields
    /// by name, so repeats get a suffix (`Signature #2`) instead of replacing
    /// the first. The confidence is the lower of label and value, because a
    /// misread label attaches the value to the wrong field.
    pub(crate) fn into_fields(self) -> Result<Vec<ExtractedField>, Violation> {
        let mut seen: HashMap<String, u32> = HashMap::new();
        self.pairs
            .iter()
            .enumerate()
            .map(|(index, pair)| {
                let label = pair.key.value.0.trim();
                if label.is_empty() {
                    return Err(Violation(format!("pairs[{index}].key: label is empty")));
                }
                let count = seen.entry(label.to_owned()).or_insert(0);
                *count += 1;
                let name = if *count == 1 {
                    label.to_owned()
                } else {
                    format!("{label} #{count}")
                };
                let mut field = normalise::field(
                    name,
                    &pair.value,
                    FieldValue::Text(pair.value.value.0.clone()),
                )?;
                let label_confidence =
                    normalise::confidence(pair.key.confidence, &format!("pairs[{index}].key"))?;
                if label_confidence < field.confidence {
                    field.confidence = label_confidence;
                }
                Ok(field)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::ModelBox;

    fn read(text: &str, confidence: f32) -> Read<Text> {
        Read {
            text: text.into(),
            value: Text(text.trim_end_matches(':').into()),
            confidence,
            boxes: vec![ModelBox {
                x: 0.1,
                y: 0.1,
                width: 0.2,
                height: 0.05,
            }],
        }
    }

    #[test]
    fn repeated_labels_get_a_suffix_and_the_lower_confidence_wins() {
        let form = FormFields {
            pairs: vec![
                KeyValue {
                    key: read("Signature:", 0.6),
                    value: read("A. Specimen", 0.95),
                },
                KeyValue {
                    key: read("Signature:", 0.9),
                    value: read("B. Specimen", 0.8),
                },
            ],
        };
        let fields = form.into_fields().unwrap();
        assert_eq!(fields[0].name, "Signature");
        assert!((fields[0].confidence.value() - 0.6).abs() < f32::EPSILON);
        assert_eq!(fields[1].name, "Signature #2");
        assert!((fields[1].confidence.value() - 0.8).abs() < f32::EPSILON);
    }

    #[test]
    fn empty_labels_are_violations() {
        let form = FormFields {
            pairs: vec![KeyValue {
                key: read("  ", 0.9),
                value: read("x", 0.9),
            }],
        };
        assert!(form.into_fields().is_err());
    }
}
