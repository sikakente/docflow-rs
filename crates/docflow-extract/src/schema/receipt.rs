//! Receipts: merchant, date, total, currency and line items.

use docflow_core::{ExtractedField, FieldValue};
use schemars::JsonSchema;
use serde::Deserialize;

use super::{CurrencyCode, Decimal, IsoDate, Read, Text};
use crate::normalise::{self, Violation};

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReceiptFields {
    /// The business name, usually printed at the top.
    pub merchant: Option<Read<Text>>,
    /// The date of purchase.
    pub date: Option<Read<IsoDate>>,
    /// The currency of every amount on the receipt. Infer it from symbols such
    /// as £ or € when no code is printed; null if it can't be told.
    pub currency: Option<Read<CurrencyCode>>,
    /// The total paid, including tax.
    pub total: Option<Read<Decimal>>,
    /// The purchased items, in the order printed.
    pub line_items: Vec<LineItem>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LineItem {
    pub description: Read<Text>,
    /// How many were bought, if printed.
    pub quantity: Option<Read<Decimal>>,
    /// The amount for the whole line (not the unit price).
    pub amount: Option<Read<Decimal>>,
}

impl ReceiptFields {
    /// Flattens the receipt into named fields. Line items are named
    /// `line_items[i].description` and so on, so each has its own evidence and
    /// can be reviewed on its own.
    pub(crate) fn into_fields(self) -> Result<Vec<ExtractedField>, Violation> {
        let currency = self.currency.as_ref().map(|read| read.value.0.as_str());
        let mut fields = Vec::new();

        if let Some(read) = &self.merchant {
            fields.push(normalise::field(
                "merchant".into(),
                read,
                FieldValue::Text(read.value.0.clone()),
            )?);
        }
        if let Some(read) = &self.date {
            fields.push(normalise::field(
                "date".into(),
                read,
                normalise::date(&read.value, "date")?,
            )?);
        }
        if let Some(read) = &self.currency {
            fields.push(normalise::field(
                "currency".into(),
                read,
                FieldValue::Text(read.value.0.clone()),
            )?);
        }
        for (index, item) in self.line_items.iter().enumerate() {
            let prefix = format!("line_items[{index}]");
            if let Some(read) = &item.quantity {
                let name = format!("{prefix}.quantity");
                let value = normalise::number(&read.value, &name)?;
                fields.push(normalise::field(name, read, value)?);
            }
            let read = &item.description;
            fields.push(normalise::field(
                format!("{prefix}.description"),
                read,
                FieldValue::Text(read.value.0.clone()),
            )?);
            if let Some(read) = &item.amount {
                let name = format!("{prefix}.amount");
                let value = normalise::money(&read.value, currency, &name)?;
                fields.push(normalise::field(name, read, value)?);
            }
        }
        if let Some(read) = &self.total {
            let value = normalise::money(&read.value, currency, "total")?;
            fields.push(normalise::field("total".into(), read, value)?);
        }
        Ok(fields)
    }
}
