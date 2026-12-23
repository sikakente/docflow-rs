//! Extracted fields and the evidence behind them.
//!
//! Every value keeps the raw text the model read, a confidence score and the
//! page regions it came from, so a reviewer can always see why a value exists.

use chrono::NaiveDate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error, PartialEq)]
pub enum ValidationError {
    #[error("confidence must be within 0.0..=1.0, got {0}")]
    ConfidenceOutOfRange(f32),
    #[error("bounding box must sit inside the page (normalised 0.0..=1.0), got {0:?}")]
    BoxOutOfPage(BoundingBox),
}

/// A model's confidence in a value, guaranteed to be within `0.0..=1.0`.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "f32", into = "f32")]
pub struct Confidence(f32);

impl Confidence {
    pub fn new(value: f32) -> Result<Self, ValidationError> {
        if (0.0..=1.0).contains(&value) {
            Ok(Self(value))
        } else {
            Err(ValidationError::ConfidenceOutOfRange(value))
        }
    }

    #[must_use]
    pub const fn value(self) -> f32 {
        self.0
    }

    /// True when the value is high enough to skip human review.
    #[must_use]
    pub fn meets(self, threshold: Self) -> bool {
        self.0 >= threshold.0
    }
}

impl TryFrom<f32> for Confidence {
    type Error = ValidationError;

    fn try_from(value: f32) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<Confidence> for f32 {
    fn from(value: Confidence) -> Self {
        value.0
    }
}

/// A region on a page, in coordinates normalised to the page size, so it holds
/// for any render resolution.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BoundingBox {
    /// 1-based page number.
    pub page: u32,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl BoundingBox {
    pub fn validate(self) -> Result<Self, ValidationError> {
        let unit = 0.0..=1.0;
        let inside = unit.contains(&self.x)
            && unit.contains(&self.y)
            && self.width >= 0.0
            && self.height >= 0.0
            && self.x + self.width <= 1.0 + f32::EPSILON
            && self.y + self.height <= 1.0 + f32::EPSILON
            && self.page >= 1;
        if inside {
            Ok(self)
        } else {
            Err(ValidationError::BoxOutOfPage(self))
        }
    }
}

/// A typed value. Dates and money are parsed at extraction time, so downstream
/// rules never compare strings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum FieldValue {
    Text(String),
    Date(NaiveDate),
    /// Amounts in minor units (pence, cents) to avoid floating-point money.
    Money {
        amount_minor: i64,
        currency: String,
    },
    Number(f64),
}

impl FieldValue {
    /// The serde tag, for messages such as "expected a date".
    #[must_use]
    pub const fn type_name(&self) -> &'static str {
        match self {
            Self::Text(_) => "text",
            Self::Date(_) => "date",
            Self::Money { .. } => "money",
            Self::Number(_) => "number",
        }
    }
}

/// One field the model extracted from a document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExtractedField {
    pub name: String,
    pub value: FieldValue,
    /// Exactly what the model read on the page, before normalisation.
    pub raw_text: String,
    pub confidence: Confidence,
    pub evidence: Vec<BoundingBox>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confidence_rejects_values_outside_unit_range() {
        assert!(Confidence::new(0.93).is_ok());
        assert_eq!(
            Confidence::new(1.2),
            Err(ValidationError::ConfidenceOutOfRange(1.2))
        );
    }

    #[test]
    fn confidence_is_validated_when_deserialised() {
        let bad: Result<Confidence, _> = serde_json::from_str("1.5");
        assert!(bad.is_err());
    }

    #[test]
    fn bounding_box_must_fit_on_the_page() {
        let ok = BoundingBox {
            page: 1,
            x: 0.1,
            y: 0.2,
            width: 0.5,
            height: 0.1,
        };
        assert!(ok.validate().is_ok());

        let spills_over = BoundingBox { width: 0.95, ..ok };
        assert!(spills_over.validate().is_err());
    }

    #[test]
    fn money_serialises_with_a_type_tag() {
        let value = FieldValue::Money {
            amount_minor: 1299,
            currency: "GBP".into(),
        };
        let json = serde_json::to_value(&value).unwrap();
        assert_eq!(json["type"], "money");
        assert_eq!(json["value"]["amount_minor"], 1299);
    }
}
