//! Turns the model's raw values into validated core types.
//!
//! Every check names the field it failed on, so a `SchemaViolation` in the
//! event log says exactly which value was wrong.

use chrono::NaiveDate;
use docflow_core::{BoundingBox, Confidence, ExtractedField, FieldValue};

use crate::schema::{Decimal, IsoDate, ModelBox, Read};

/// A value that breaks a rule, with the field path in the message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation(pub String);

impl Violation {
    fn at(path: &str, message: impl std::fmt::Display) -> Self {
        Self(format!("{path}: {message}"))
    }
}

pub fn confidence(value: f32, path: &str) -> Result<Confidence, Violation> {
    Confidence::new(value).map_err(|error| Violation::at(path, error))
}

/// Checks boxes fit on the page. The extractor sees one page image at a time,
/// so every box is on page 1 of that image.
pub fn boxes(boxes: &[ModelBox], path: &str) -> Result<Vec<BoundingBox>, Violation> {
    boxes
        .iter()
        .map(|b| {
            BoundingBox {
                page: 1,
                x: b.x,
                y: b.y,
                width: b.width,
                height: b.height,
            }
            .validate()
            .map_err(|error| Violation::at(path, error))
        })
        .collect()
}

pub fn date(value: &IsoDate, path: &str) -> Result<FieldValue, Violation> {
    NaiveDate::parse_from_str(&value.0, "%Y-%m-%d")
        .map(FieldValue::Date)
        .map_err(|error| Violation::at(path, format!("`{}` is not a date: {error}", value.0)))
}

pub fn number(value: &Decimal, path: &str) -> Result<FieldValue, Violation> {
    value
        .0
        .parse()
        .map(FieldValue::Number)
        .map_err(|error| Violation::at(path, format!("`{}` is not a number: {error}", value.0)))
}

/// Money in minor units of `currency`. With no currency known, the amount is
/// kept as a plain number rather than guessed into a currency.
pub fn money(value: &Decimal, currency: Option<&str>, path: &str) -> Result<FieldValue, Violation> {
    let Some(currency) = currency else {
        return number(value, path);
    };
    let amount_minor = minor_units(&value.0, minor_digits(currency))
        .ok_or_else(|| Violation::at(path, format!("`{}` is not a {currency} amount", value.0)))?;
    Ok(FieldValue::Money {
        amount_minor,
        currency: currency.to_owned(),
    })
}

/// Digits after the decimal point for an ISO 4217 currency. Most use two;
/// these are the exceptions in the ISO list.
fn minor_digits(currency: &str) -> u32 {
    match currency {
        "BIF" | "CLP" | "DJF" | "GNF" | "ISK" | "JPY" | "KMF" | "KRW" | "PYG" | "RWF" | "UGX"
        | "UYI" | "VND" | "VUV" | "XAF" | "XOF" | "XPF" => 0,
        "BHD" | "IQD" | "JOD" | "KWD" | "LYD" | "OMR" | "TND" => 3,
        _ => 2,
    }
}

/// Converts a decimal string to integer minor units without going through
/// floating point. Extra fractional digits are allowed only if they are zero
/// (`1730.00` yen is 1730), so a value is never silently rounded.
fn minor_units(decimal: &str, digits: u32) -> Option<i64> {
    let (negative, unsigned) = match decimal.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, decimal),
    };
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let all_digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if whole.is_empty() || !all_digits(whole) || !all_digits(fraction) {
        return None;
    }
    let width = usize::try_from(digits).ok()?;
    let (kept, dropped) = fraction.split_at(fraction.len().min(width));
    if dropped.bytes().any(|b| b != b'0') {
        return None;
    }
    let scale = 10_i64.checked_pow(digits)?;
    let fraction_value = if kept.is_empty() {
        0
    } else {
        kept.parse::<i64>().ok()? * 10_i64.checked_pow(digits - u32::try_from(kept.len()).ok()?)?
    };
    let amount = whole
        .parse::<i64>()
        .ok()?
        .checked_mul(scale)?
        .checked_add(fraction_value)?;
    Some(if negative { -amount } else { amount })
}

/// Builds a field from a model reading once its value has been typed.
pub fn field<V>(
    name: String,
    read: &Read<V>,
    value: FieldValue,
) -> Result<ExtractedField, Violation> {
    Ok(ExtractedField {
        confidence: confidence(read.confidence, &format!("{name}.confidence"))?,
        evidence: boxes(&read.boxes, &format!("{name}.boxes"))?,
        raw_text: read.text.clone(),
        value,
        name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimals_become_minor_units_without_rounding() {
        assert_eq!(minor_units("12.30", 2), Some(1230));
        assert_eq!(minor_units("12.3", 2), Some(1230));
        assert_eq!(minor_units("12", 2), Some(1200));
        assert_eq!(minor_units("-0.05", 2), Some(-5));
        assert_eq!(minor_units("1730.00", 0), Some(1730));
        assert_eq!(minor_units("1.250", 3), Some(1250));
        assert_eq!(minor_units("12.345", 2), None, "would round");
        assert_eq!(minor_units("1,234.50", 2), None);
        assert_eq!(minor_units(".5", 2), None);
        assert_eq!(minor_units("99999999999999999999", 2), None, "overflow");
    }

    #[test]
    fn money_uses_the_currency_exponent() {
        let yen = money(&Decimal("980".into()), Some("JPY"), "total").unwrap();
        assert_eq!(
            yen,
            FieldValue::Money {
                amount_minor: 980,
                currency: "JPY".into()
            }
        );
        let dinar = money(&Decimal("1.5".into()), Some("KWD"), "total").unwrap();
        assert!(matches!(
            dinar,
            FieldValue::Money {
                amount_minor: 1500,
                ..
            }
        ));
    }

    #[test]
    fn money_without_a_currency_stays_a_number() {
        let value = money(&Decimal("4.20".into()), None, "total").unwrap();
        assert_eq!(value, FieldValue::Number(4.2));
    }

    #[test]
    fn impossible_dates_are_violations_naming_the_field() {
        let error = date(&IsoDate("2026-02-30".into()), "date").unwrap_err();
        assert!(error.0.starts_with("date: `2026-02-30`"), "{error:?}");
    }

    #[test]
    fn boxes_off_the_page_are_violations() {
        let off = ModelBox {
            x: 0.9,
            y: 0.1,
            width: 0.5,
            height: 0.1,
        };
        assert!(boxes(&[off], "total.boxes").is_err());
    }
}
