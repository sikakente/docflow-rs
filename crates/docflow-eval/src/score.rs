//! Compares one extraction with its label.
//!
//! Each field slot ends up as exactly one [`Outcome`]. A wrong value counts
//! against precision (something false was reported) and recall (the truth was
//! not). Exact match is stricter than either: right slots out of all slots,
//! including ones the model invented.
//!
//! Table rows are lined up before they are compared. By index alone, a model
//! that misses the first item would get every later item wrong too, and the
//! score would say "read nothing" when it means "skipped a line".

use std::collections::{BTreeMap, BTreeSet};

use docflow_core::currency::minor_digits;
use docflow_core::{Confidence, ExtractedField, FieldValue};
use serde::Serialize;

use crate::label::{EVERYTHING, Label, LabelField};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Correct,
    /// Found, with the wrong value.
    Wrong,
    /// Labelled but not found.
    Missing,
    /// Found, but not on the page according to the label.
    Spurious,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldScore {
    /// The label's name for the field, or the model's if it is spurious.
    pub name: String,
    pub outcome: Outcome,
    /// `None` when the field is missing: nothing was predicted.
    pub confidence: Option<Confidence>,
    pub expected: Option<FieldValue>,
    pub predicted: Option<FieldValue>,
}

/// The name shared by a column of table rows: `line_items[2].amount` is
/// reported under `line_items[].amount`.
#[must_use]
pub fn group(name: &str) -> String {
    row(name).map_or_else(
        || name.to_owned(),
        |(table, _, column)| format!("{table}[].{column}"),
    )
}

/// Splits `line_items[2].amount` into table, row and column.
fn row(name: &str) -> Option<(&str, usize, &str)> {
    let (table, rest) = name.split_once('[')?;
    let (index, column) = rest.split_once("].")?;
    Some((table, index.parse().ok()?, column))
}

type Row<'a, T> = BTreeMap<&'a str, &'a T>;

/// Fields arranged as table → row → column. Plain fields such as `total` are
/// the columns of a single row in a nameless table.
fn tables<'a, T>(
    fields: impl Iterator<Item = (&'a str, &'a T)>,
) -> BTreeMap<&'a str, Vec<Row<'a, T>>> {
    let mut tables: BTreeMap<&str, BTreeMap<usize, Row<'a, T>>> = BTreeMap::new();
    for (name, field) in fields {
        let (table, index, column) = row(name).unwrap_or(("", 0, name));
        let rows = tables.entry(table).or_default();
        rows.entry(index).or_default().insert(column, field);
    }
    tables
        .into_iter()
        .map(|(table, rows)| (table, rows.into_values().collect()))
        .collect()
}

/// Scores every slot of a page. Whether the kind is right is a separate
/// question, left to the caller.
#[must_use]
pub fn score(label: &Label, predicted: &[ExtractedField]) -> Vec<FieldScore> {
    let mut expected = tables(label.fields.iter().map(|f| (f.name.as_str(), f)));
    let mut predicted = tables(predicted.iter().map(|f| (f.name.as_str(), f)));
    let names: BTreeSet<&str> = expected.keys().chain(predicted.keys()).copied().collect();

    let mut scores = Vec::new();
    for table in names {
        let expected = expected.remove(table).unwrap_or_default();
        let predicted = predicted.remove(table).unwrap_or_default();
        for (left, right) in align(&expected, &predicted) {
            let columns: BTreeSet<&str> = left
                .iter()
                .flat_map(|row| row.keys())
                .chain(right.iter().flat_map(|row| row.keys()))
                .copied()
                .collect();
            scores.extend(columns.into_iter().filter_map(|column| {
                let expected = left.and_then(|row| row.get(column).copied());
                let predicted = right.and_then(|row| row.get(column).copied());
                compare(label, expected, predicted)
            }));
        }
    }
    scores
}

type Pair<'r, 'a> = (
    Option<&'r Row<'a, LabelField>>,
    Option<&'r Row<'a, ExtractedField>>,
);

/// Pairs rows in order so that as many values as possible agree (a longest
/// common subsequence, weighted by matching columns). Rows with nothing in
/// common still pair up when that costs nothing, so a misread row counts as
/// wrong rather than as one missing and one invented.
fn align<'r, 'a>(
    expected: &'r [Row<'a, LabelField>],
    predicted: &'r [Row<'a, ExtractedField>],
) -> Vec<Pair<'r, 'a>> {
    let (n, m) = (expected.len(), predicted.len());
    // One agreeing value outweighs any number of bare pairings.
    let weight = n.min(m) + 1;
    let gain = |i: usize, j: usize| {
        let agree = expected[i]
            .iter()
            .filter(|(column, label)| {
                let found = predicted[j].get(*column);
                found.is_some_and(|field| {
                    label
                        .value
                        .as_ref()
                        .is_some_and(|v| value_matches(v, field))
                })
            })
            .count();
        agree * weight + 1
    };
    // best[i][j]: the most that rows i.. and j.. can score together.
    let mut best = vec![vec![0; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            best[i][j] = (gain(i, j) + best[i + 1][j + 1])
                .max(best[i + 1][j])
                .max(best[i][j + 1]);
        }
    }

    let (mut i, mut j) = (0, 0);
    let mut pairs = Vec::with_capacity(n.max(m));
    while i < n && j < m {
        if best[i][j] == gain(i, j) + best[i + 1][j + 1] {
            pairs.push((Some(&expected[i]), Some(&predicted[j])));
            (i, j) = (i + 1, j + 1);
        } else if best[i][j] == best[i + 1][j] {
            pairs.push((Some(&expected[i]), None));
            i += 1;
        } else {
            pairs.push((None, Some(&predicted[j])));
            j += 1;
        }
    }
    pairs.extend(expected[i..].iter().map(|row| (Some(row), None)));
    pairs.extend(predicted[j..].iter().map(|row| (None, Some(row))));
    pairs
}

/// The outcome for one slot, or `None` if the label can't say.
fn compare(
    label: &Label,
    expected: Option<&LabelField>,
    predicted: Option<&ExtractedField>,
) -> Option<FieldScore> {
    let outcome = match (expected, predicted) {
        (Some(field), _) if !field.verified => return None,
        (Some(field), predicted) => match (&field.value, predicted) {
            (Some(value), Some(found)) if value_matches(value, found) => Outcome::Correct,
            (Some(_), Some(_)) => Outcome::Wrong,
            (Some(_), None) => Outcome::Missing,
            (None, Some(_)) => Outcome::Spurious,
            (None, None) => return None,
        },
        (None, Some(found)) => {
            let group = group(&found.name);
            if label
                .unlabelled
                .iter()
                .any(|u| u == EVERYTHING || *u == group)
            {
                return None;
            }
            Outcome::Spurious
        }
        (None, None) => return None,
    };
    Some(FieldScore {
        name: expected
            .map(|f| &f.name)
            .or(predicted.map(|f| &f.name))?
            .clone(),
        outcome,
        confidence: predicted.map(|f| f.confidence),
        expected: expected.and_then(|f| f.value.clone()),
        predicted: predicted.map(|f| f.value.clone()),
    })
}

/// Whether a prediction is the labelled value. Text must match exactly apart
/// from runs of whitespace; there is no partial credit for a near miss.
fn value_matches(expected: &FieldValue, found: &ExtractedField) -> bool {
    match (expected, &found.value) {
        (FieldValue::Text(a), FieldValue::Text(b)) => same_text(a, b),
        // A label that couldn't be read as a number (see `cord`).
        (FieldValue::Text(a), _) => same_text(a, &found.raw_text),
        (FieldValue::Number(a), FieldValue::Number(b)) => same_number(*a, *b),
        // CORD labels amounts without a currency, so only the amount counts.
        (
            FieldValue::Number(a),
            FieldValue::Money {
                amount_minor,
                currency,
            },
        ) => {
            #[expect(clippy::cast_precision_loss, reason = "receipt amounts fit in f64")]
            let minor = *amount_minor as f64;
            same_number(*a * 10_f64.powf(f64::from(minor_digits(currency))), minor)
        }
        (a, b) => a == b,
    }
}

fn same_text(a: &str, b: &str) -> bool {
    a.split_whitespace().eq(b.split_whitespace())
}

/// Equal up to floating-point noise from parsing and scaling.
fn same_number(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

/// How many slots had each outcome, and the ratios that follow.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    pub correct: u32,
    pub wrong: u32,
    pub missing: u32,
    pub spurious: u32,
}

impl Counts {
    pub fn add(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Correct => self.correct += 1,
            Outcome::Wrong => self.wrong += 1,
            Outcome::Missing => self.missing += 1,
            Outcome::Spurious => self.spurious += 1,
        }
    }

    /// Slots the label has a value for.
    #[must_use]
    pub fn labelled(&self) -> u32 {
        self.correct + self.wrong + self.missing
    }

    /// Of the values reported, how many are right.
    #[must_use]
    pub fn precision(&self) -> Option<f64> {
        ratio(self.correct, self.correct + self.wrong + self.spurious)
    }

    /// Of the values on the page, how many were found.
    #[must_use]
    pub fn recall(&self) -> Option<f64> {
        ratio(self.correct, self.labelled())
    }

    /// Of all slots, labelled or invented, how many are right.
    #[must_use]
    pub fn exact_match(&self) -> Option<f64> {
        ratio(self.correct, self.labelled() + self.spurious)
    }
}

/// `None` for an empty denominator: no data is not a score of zero.
pub(crate) fn ratio(part: u32, whole: u32) -> Option<f64> {
    (whole > 0).then(|| f64::from(part) / f64::from(whole))
}

#[cfg(test)]
mod tests {
    use docflow_core::DocumentKind;

    use super::*;

    fn text(value: &str) -> FieldValue {
        FieldValue::Text(value.into())
    }

    fn labelled(name: &str, value: Option<FieldValue>) -> LabelField {
        LabelField {
            name: name.into(),
            value,
            raw_text: String::new(),
            evidence: vec![],
            verified: true,
        }
    }

    fn label(fields: Vec<LabelField>) -> Label {
        Label {
            specimen: true,
            image: "x.png".into(),
            kind: DocumentKind::Receipt,
            fields,
            unlabelled: vec![],
        }
    }

    fn found(name: &str, value: FieldValue) -> ExtractedField {
        ExtractedField {
            name: name.into(),
            value,
            raw_text: "raw".into(),
            confidence: Confidence::new(0.9).unwrap(),
            evidence: vec![],
        }
    }

    fn outcomes(label: &Label, predicted: &[ExtractedField]) -> Vec<(String, Outcome)> {
        score(label, predicted)
            .into_iter()
            .map(|s| (s.name, s.outcome))
            .collect()
    }

    #[test]
    fn every_slot_gets_one_outcome() {
        let label = label(vec![
            labelled("a", Some(text("Corner  Shop"))),
            labelled("b", Some(text("GBP"))),
            labelled("c", Some(text("x"))),
        ]);
        let predicted = [
            found("a", text("Corner Shop")),
            found("b", text("EUR")),
            found("d", text("invented")),
        ];

        let scores = score(&label, &predicted);
        let mut counts = Counts::default();
        for score in &scores {
            counts.add(score.outcome);
        }

        assert_eq!(
            outcomes(&label, &predicted),
            [
                ("a".into(), Outcome::Correct),
                ("b".into(), Outcome::Wrong),
                ("c".into(), Outcome::Missing),
                ("d".into(), Outcome::Spurious),
            ]
        );
        assert_eq!(counts.precision(), Some(1.0 / 3.0));
        assert_eq!(counts.recall(), Some(1.0 / 3.0));
        assert_eq!(counts.exact_match(), Some(0.25));
        assert_eq!(Counts::default().precision(), None);
    }

    #[test]
    fn a_skipped_row_does_not_make_later_rows_wrong() {
        let row = |i: usize, name: &str| {
            labelled(&format!("line_items[{i}].description"), Some(text(name)))
        };
        let label = label(vec![row(0, "Bun"), row(1, "Loaf"), row(2, "Tea")]);
        let predicted = [
            found("line_items[0].description", text("Loaf")),
            found("line_items[1].description", text("Teq")),
        ];

        assert_eq!(
            outcomes(&label, &predicted),
            [
                ("line_items[0].description".into(), Outcome::Missing),
                ("line_items[1].description".into(), Outcome::Correct),
                // Misread, not one missing row plus one invented row.
                ("line_items[2].description".into(), Outcome::Wrong),
            ]
        );
    }

    #[test]
    fn what_the_label_does_not_know_is_not_scored() {
        let mut label = label(vec![
            LabelField {
                verified: false,
                ..labelled("total", Some(text("1")))
            },
            labelled("date", None),
        ]);
        label.unlabelled = vec!["merchant".into(), "line_items[].amount".into()];
        let predicted = [
            found("total", text("2")),
            found("date", text("rejected by a reviewer")),
            found("merchant", text("Shop")),
            found("line_items[4].amount", FieldValue::Number(1.0)),
        ];

        assert_eq!(
            outcomes(&label, &predicted),
            [("date".into(), Outcome::Spurious)]
        );
        assert_eq!(outcomes(&label, &[]), []);
    }

    #[test]
    fn an_amount_without_a_currency_matches_money() {
        let money = |amount_minor, currency: &str| {
            found(
                "total",
                FieldValue::Money {
                    amount_minor,
                    currency: currency.into(),
                },
            )
        };
        let expected = FieldValue::Number(45_500.0);
        assert!(value_matches(&expected, &money(4_550_000, "IDR")));
        assert!(value_matches(&expected, &money(45_500, "JPY")));
        assert!(!value_matches(&expected, &money(45_500, "IDR")));
        assert!(value_matches(&text("raw"), &money(0, "IDR")));
    }
}
