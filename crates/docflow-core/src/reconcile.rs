//! Cross-field checks that run after extraction.
//!
//! A model can read every value with high confidence and still be wrong: a
//! misread digit in the total, a day and month swapped into next year, a
//! currency code that doesn't exist. Each field looks fine on its own; the
//! problem only shows when fields are compared with each other or with the
//! calendar. These rules do that.
//!
//! A broken rule flags the field for review. It never fails the document:
//! most of the extraction is probably right, and a reviewer can settle the
//! rest faster than a re-run would. Everything here is a pure function of the
//! fields, the date and the config, so the workflow can journal the result
//! and replay it exactly.

use std::collections::BTreeSet;

use chrono::{Days, NaiveDate};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::currency::is_iso_4217;
use crate::document::DocumentKind;
use crate::events::DocumentEvent;
use crate::extraction::{Confidence, ExtractedField, FieldValue};

/// A reconciliation rule. Stored on `FieldFlagged`, so variants are only ever
/// added, never renamed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Rule {
    /// Receipt line amounts add up to the total, within a tolerance.
    LineItemsMatchTotal,
    /// The purchase date is not after today.
    DateNotInFuture,
    /// The currency is a circulating ISO 4217 code.
    CurrencyIsIso4217,
}

/// Settings for reconciliation, read from configuration by the worker.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ReconcileConfig {
    /// Fields at or above this confidence, with no flags, need no review.
    pub auto_approve: Confidence,
    /// How far line items may be from the total, in minor units. Rounding on
    /// per-line tax can leave a penny or two.
    pub total_tolerance_minor: i64,
    /// Days a date may sit after `today`. The worker's clock is UTC, and a
    /// receipt printed this evening in Auckland is dated tomorrow there.
    pub date_slack_days: u32,
}

impl ReconcileConfig {
    #[must_use]
    pub fn new(auto_approve: Confidence) -> Self {
        Self {
            auto_approve,
            total_tolerance_minor: 2,
            date_slack_days: 1,
        }
    }
}

/// A field that broke a rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Flag {
    pub field_name: String,
    pub rule: Rule,
    /// What was compared, for the reviewer: "line items sum to 1250 but the
    /// total is 1520".
    pub detail: String,
}

/// The outcome of reconciling one extraction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reconciliation {
    pub flags: Vec<Flag>,
    /// Fields that need a person: below the threshold or flagged. Sorted.
    pub pending: Vec<String>,
}

impl Reconciliation {
    /// True when no field needs review. A document without any fields still
    /// does; [`DocumentState::status`](crate::DocumentState::status) decides that.
    #[must_use]
    pub fn auto_approved(&self) -> bool {
        self.pending.is_empty()
    }

    /// One `FieldFlagged` per flag. Low confidence alone is not recorded as an
    /// event: the state derives it from the threshold at read time.
    #[must_use]
    pub fn flag_events(&self) -> Vec<DocumentEvent> {
        self.flags
            .iter()
            .map(|flag| DocumentEvent::FieldFlagged {
                field_name: flag.field_name.clone(),
                rule: flag.rule,
                detail: flag.detail.clone(),
            })
            .collect()
    }
}

/// Checks `fields` of a document of `kind`, as of `today`.
#[must_use]
pub fn reconcile(
    kind: DocumentKind,
    fields: &[ExtractedField],
    today: NaiveDate,
    config: &ReconcileConfig,
) -> Reconciliation {
    let flags = match kind {
        DocumentKind::Receipt => receipt_flags(fields, today, config),
        // Forms have no cross-field rules yet; other kinds have no schema.
        DocumentKind::Form
        | DocumentKind::Invoice
        | DocumentKind::Letter
        | DocumentKind::Unknown => Vec::new(),
    };
    let mut pending: BTreeSet<String> = fields
        .iter()
        .filter(|field| !field.confidence.meets(config.auto_approve))
        .map(|field| field.name.clone())
        .collect();
    pending.extend(flags.iter().map(|flag| flag.field_name.clone()));
    Reconciliation {
        flags,
        pending: pending.into_iter().collect(),
    }
}

fn receipt_flags(
    fields: &[ExtractedField],
    today: NaiveDate,
    config: &ReconcileConfig,
) -> Vec<Flag> {
    let find = |name: &str| fields.iter().find(|field| field.name == name);
    let mut flags = Vec::new();

    if let Some(FieldValue::Text(code)) = find("currency").map(|field| &field.value)
        && !is_iso_4217(code)
    {
        flags.push(Flag {
            field_name: "currency".into(),
            rule: Rule::CurrencyIsIso4217,
            detail: format!("`{code}` is not an ISO 4217 currency code"),
        });
    }

    if let Some(FieldValue::Date(date)) = find("date").map(|field| &field.value) {
        let latest = today
            .checked_add_days(Days::new(config.date_slack_days.into()))
            .unwrap_or(NaiveDate::MAX);
        if *date > latest {
            flags.push(Flag {
                field_name: "date".into(),
                rule: Rule::DateNotInFuture,
                detail: format!("{date} is after today ({today})"),
            });
        }
    }

    if let Some(FieldValue::Money {
        amount_minor: total,
        currency,
    }) = find("total").map(|field| &field.value)
        && let Some(sum) = line_item_sum(fields, currency)
        && (sum - total).abs() > config.total_tolerance_minor
    {
        flags.push(Flag {
            field_name: "total".into(),
            rule: Rule::LineItemsMatchTotal,
            detail: format!(
                "line items sum to {sum} but the total is {total} ({currency} minor units)"
            ),
        });
    }
    flags
}

/// The sum of line amounts in `currency`, or `None` when there are no line
/// amounts or they can't be compared (another currency, no currency, or an
/// overflow). Those cases are left to review by confidence rather than
/// flagged, since the rule can't say anything about them.
fn line_item_sum(fields: &[ExtractedField], currency: &str) -> Option<i64> {
    let mut amounts = fields
        .iter()
        .filter(|field| field.name.starts_with("line_items[") && field.name.ends_with("].amount"))
        .peekable();
    amounts.peek()?;
    amounts.try_fold(0_i64, |sum, field| match &field.value {
        FieldValue::Money {
            amount_minor,
            currency: line_currency,
        } if line_currency == currency => sum.checked_add(*amount_minor),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> ReconcileConfig {
        ReconcileConfig::new(Confidence::new(0.9).unwrap())
    }

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, 20).unwrap()
    }

    fn field(name: &str, value: FieldValue, confidence: f32) -> ExtractedField {
        ExtractedField {
            name: name.into(),
            value,
            raw_text: "SPECIMEN".into(),
            confidence: Confidence::new(confidence).unwrap(),
            evidence: vec![],
        }
    }

    fn gbp(amount_minor: i64) -> FieldValue {
        FieldValue::Money {
            amount_minor,
            currency: "GBP".into(),
        }
    }

    /// A consistent SPECIMEN receipt: 3.50 + 4.25 = 7.75 GBP.
    fn receipt() -> Vec<ExtractedField> {
        vec![
            field(
                "date",
                FieldValue::Date(NaiveDate::from_ymd_opt(2026, 12, 19).unwrap()),
                0.98,
            ),
            field("currency", FieldValue::Text("GBP".into()), 0.97),
            field("line_items[0].amount", gbp(350), 0.95),
            field("line_items[1].amount", gbp(425), 0.95),
            field("total", gbp(775), 0.99),
        ]
    }

    fn set(fields: &mut [ExtractedField], name: &str, value: FieldValue) {
        fields.iter_mut().find(|f| f.name == name).unwrap().value = value;
    }

    fn rules(result: &Reconciliation) -> Vec<(&str, Rule)> {
        result
            .flags
            .iter()
            .map(|flag| (flag.field_name.as_str(), flag.rule))
            .collect()
    }

    #[test]
    fn a_consistent_confident_receipt_is_auto_approved() {
        let result = reconcile(DocumentKind::Receipt, &receipt(), today(), &config());
        assert_eq!(result.flags, vec![]);
        assert!(result.auto_approved());
    }

    #[test]
    fn low_confidence_fields_are_pending_without_flags() {
        let mut fields = receipt();
        fields[0].confidence = Confidence::new(0.4).unwrap();
        let result = reconcile(DocumentKind::Receipt, &fields, today(), &config());
        assert_eq!(result.flags, vec![]);
        assert_eq!(result.pending, vec!["date".to_owned()]);
        assert_eq!(result.flag_events(), vec![]);
    }

    #[test]
    fn a_total_that_disagrees_with_the_lines_is_flagged() {
        let mut fields = receipt();
        set(&mut fields, "total", gbp(1775));
        let result = reconcile(DocumentKind::Receipt, &fields, today(), &config());
        assert_eq!(rules(&result), vec![("total", Rule::LineItemsMatchTotal)]);
        assert!(result.flags[0].detail.contains("775"), "{:?}", result.flags);
        assert_eq!(result.pending, vec!["total".to_owned()]);
    }

    #[test]
    fn small_rounding_differences_are_tolerated() {
        let mut fields = receipt();
        set(&mut fields, "total", gbp(777));
        let result = reconcile(DocumentKind::Receipt, &fields, today(), &config());
        assert!(result.auto_approved(), "{result:?}");

        set(&mut fields, "total", gbp(778));
        let result = reconcile(DocumentKind::Receipt, &fields, today(), &config());
        assert_eq!(rules(&result), vec![("total", Rule::LineItemsMatchTotal)]);
    }

    #[test]
    fn lines_in_another_currency_are_not_compared() {
        let mut fields = receipt();
        set(
            &mut fields,
            "line_items[1].amount",
            FieldValue::Money {
                amount_minor: 99_999,
                currency: "EUR".into(),
            },
        );
        let result = reconcile(DocumentKind::Receipt, &fields, today(), &config());
        assert_eq!(result.flags, vec![]);
    }

    #[test]
    fn a_receipt_without_lines_skips_the_sum() {
        let fields: Vec<_> = receipt()
            .into_iter()
            .filter(|f| !f.name.starts_with("line_items"))
            .collect();
        let result = reconcile(DocumentKind::Receipt, &fields, today(), &config());
        assert!(result.auto_approved());
    }

    #[test]
    fn future_dates_are_flagged_after_a_day_of_slack() {
        let mut fields = receipt();
        let tomorrow = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap();
        set(&mut fields, "date", FieldValue::Date(tomorrow));
        assert!(reconcile(DocumentKind::Receipt, &fields, today(), &config()).auto_approved());

        // 12/02 read as 2 December would be fine; read as next February it isn't.
        let swapped = NaiveDate::from_ymd_opt(2027, 2, 12).unwrap();
        set(&mut fields, "date", FieldValue::Date(swapped));
        let result = reconcile(DocumentKind::Receipt, &fields, today(), &config());
        assert_eq!(rules(&result), vec![("date", Rule::DateNotInFuture)]);
    }

    #[test]
    fn unknown_currency_codes_are_flagged() {
        let mut fields = receipt();
        set(&mut fields, "currency", FieldValue::Text("G8P".into()));
        let result = reconcile(DocumentKind::Receipt, &fields, today(), &config());
        assert_eq!(rules(&result), vec![("currency", Rule::CurrencyIsIso4217)]);
    }

    #[test]
    fn flags_become_field_flagged_events() {
        let mut fields = receipt();
        set(&mut fields, "currency", FieldValue::Text("XYZ".into()));
        let events = reconcile(DocumentKind::Receipt, &fields, today(), &config()).flag_events();
        assert!(matches!(
            &events[..],
            [DocumentEvent::FieldFlagged { field_name, rule: Rule::CurrencyIsIso4217, .. }]
                if field_name == "currency"
        ));
    }

    #[test]
    fn forms_have_no_cross_field_rules() {
        let fields = vec![field("name", FieldValue::Text("SPECIMEN".into()), 0.95)];
        let result = reconcile(DocumentKind::Form, &fields, today(), &config());
        assert!(result.auto_approved());
    }
}
