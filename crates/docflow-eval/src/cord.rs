//! Loads a local copy of [CORD](https://github.com/clovaai/cord), a public
//! dataset of Indonesian receipts (CC BY 4.0).
//!
//! The dataset is never committed. `scripts/fetch-cord.py` downloads it and
//! writes one split as `image/<id>.png` next to `json/<id>.json`, the layout
//! of the original release.
//!
//! CORD labels words, not our schema, so this maps what overlaps:
//!
//! | CORD category | docflow field |
//! |---|---|
//! | `menu.nm` | `line_items[i].description` |
//! | `menu.cnt` | `line_items[i].quantity` |
//! | `menu.price` | `line_items[i].amount` |
//! | `total.total_price` | `total` |
//!
//! Store names and dates were removed from CORD's labels for legal reasons
//! and the currency isn't labelled, so those are marked unlabelled.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::bail;
use docflow_core::{DocumentKind, FieldValue};
use serde::Deserialize;

use crate::label::{Case, Label, LabelField, json_files, read_json, read_page, stem};

#[derive(Debug, Deserialize)]
struct Annotation {
    valid_line: Vec<Line>,
}

#[derive(Debug, Deserialize)]
struct Line {
    words: Vec<Word>,
    category: String,
    /// Lines of one purchased item share a group.
    group_id: i64,
}

#[derive(Debug, Deserialize)]
struct Word {
    text: String,
    /// 1 for a printed label ("TOTAL"), 0 for a value.
    #[serde(default)]
    is_key: u8,
}

/// Loads the first `limit` receipts of one split (a directory holding
/// `image/` and `json/`).
pub fn load(split: &Path, limit: Option<usize>) -> anyhow::Result<Vec<Case>> {
    let mut cases = Vec::new();
    let paths = json_files(&split.join("json"))?;
    for path in paths.iter().take(limit.unwrap_or(usize::MAX)) {
        let id = stem(path);
        let image = format!("{id}.png");
        cases.push(Case {
            page: read_page(&split.join("image").join(&image))?,
            label: label(image, &read_json(path)?),
            id,
        });
    }
    if cases.is_empty() {
        bail!("no CORD annotations in {}/json", split.display());
    }
    Ok(cases)
}

fn label(image: String, annotation: &Annotation) -> Label {
    // Group by item, in the order items first appear. A name wrapped over
    // two lines comes as two entries, which are joined.
    let mut order: Vec<i64> = Vec::new();
    let mut texts: BTreeMap<(i64, &str), String> = BTreeMap::new();
    let mut total: Option<(i64, String)> = None;
    for line in &annotation.valid_line {
        let words: Vec<&str> = line
            .words
            .iter()
            .filter(|word| word.is_key == 0 && !word.text.trim().is_empty())
            .map(|word| word.text.trim())
            .collect();
        if words.is_empty() {
            continue;
        }
        let text = words.join(" ");
        match line.category.as_str() {
            "menu.nm" | "menu.cnt" | "menu.price" => {
                if !order.contains(&line.group_id) {
                    order.push(line.group_id);
                }
                append(
                    texts.entry((line.group_id, &line.category)).or_default(),
                    &text,
                );
            }
            // The first total printed; a repeat is usually the same amount.
            "total.total_price" => match &mut total {
                None => total = Some((line.group_id, text)),
                Some((group, kept)) if *group == line.group_id => append(kept, &text),
                Some(_) => {}
            },
            _ => {}
        }
    }

    let mut fields = Vec::new();
    for (index, group) in order.iter().enumerate() {
        for (category, suffix) in [
            ("menu.cnt", "quantity"),
            ("menu.nm", "description"),
            ("menu.price", "amount"),
        ] {
            if let Some(text) = texts.remove(&(*group, category)) {
                let numeric = category != "menu.nm";
                fields.push(field(
                    format!("line_items[{index}].{suffix}"),
                    text,
                    numeric,
                ));
            }
        }
    }
    if let Some((_, text)) = total {
        fields.push(field("total".into(), text, true));
    }
    Label {
        specimen: false,
        image,
        kind: DocumentKind::Receipt,
        fields,
        unlabelled: ["merchant", "date", "currency"].map(Into::into).into(),
    }
}

fn append(kept: &mut String, text: &str) {
    if !kept.is_empty() {
        kept.push(' ');
    }
    kept.push_str(text);
}

/// Amounts become plain numbers: the label has no currency. One that can't be
/// read stays text and is compared with the text the model read, so a label is
/// never dropped to flatter the score.
fn field(name: String, text: String, numeric: bool) -> LabelField {
    let number = if numeric { number(&text) } else { None };
    LabelField {
        name,
        value: Some(number.map_or_else(|| FieldValue::Text(text.clone()), FieldValue::Number)),
        raw_text: text,
        evidence: vec![],
        verified: true,
    }
}

/// Reads `Rp 45,500`, `45.500`, `1x` or `45,500.00`. A last separator followed
/// by one or two digits is a decimal point; any other separates thousands.
fn number(text: &str) -> Option<f64> {
    let text = text.trim_matches(|c: char| !c.is_ascii_digit() && c != '-');
    if text.is_empty() {
        return None;
    }
    let clean = |s: &str| s.replace(['.', ','], "");
    let (whole, fraction) = match text.rfind(['.', ',']) {
        Some(at) if (1..=2).contains(&(text.len() - at - 1)) => (&text[..at], &text[at + 1..]),
        _ => (text, "0"),
    };
    format!("{}.{fraction}", clean(whole)).parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_ways_cord_prints_numbers() {
        for (text, expected) in [
            ("45,500", 45_500.0),
            ("Rp. 45.500", 45_500.0),
            ("1,591,600", 1_591_600.0),
            ("45,500.00", 45_500.0),
            ("2 x", 2.0),
            ("-5.000", -5000.0),
        ] {
            assert_eq!(number(text), Some(expected), "{text}");
        }
        // Not one number, so not guessed at.
        assert_eq!(number("FREE"), None);
        assert_eq!(number("2 x 5.000"), None);
    }

    /// Written for this test in CORD's shape; not taken from the dataset.
    #[test]
    fn maps_items_and_total_and_skips_printed_keys() {
        let annotation = serde_json::from_value(serde_json::json!({
            "meta": {"split": "test"},
            "valid_line": [
                {"category": "menu.cnt", "group_id": 3, "words": [{"text": "2", "is_key": 0}]},
                {"category": "menu.nm", "group_id": 3, "words": [
                    {"text": "ES", "is_key": 0}, {"text": "CONTOH", "is_key": 0}]},
                {"category": "menu.price", "group_id": 3, "words": [{"text": "20.000", "is_key": 0}]},
                {"category": "menu.nm", "group_id": 4, "words": [{"text": "ROTI", "is_key": 0}]},
                {"category": "menu.nm", "group_id": 4, "words": [{"text": "SPESIMEN", "is_key": 0}]},
                {"category": "menu.price", "group_id": 4, "words": [{"text": "GRATIS", "is_key": 0}]},
                {"category": "total.total_price", "group_id": 9, "words": [
                    {"text": "TOTAL", "is_key": 1}, {"text": "20.000", "is_key": 0}]},
            ],
        }))
        .unwrap();

        let label = label("x.png".into(), &annotation);

        let fields: Vec<_> = label
            .fields
            .iter()
            .map(|f| (f.name.as_str(), f.value.clone().unwrap()))
            .collect();
        let text = |s: &str| FieldValue::Text(s.into());
        assert_eq!(
            fields,
            [
                ("line_items[0].quantity", FieldValue::Number(2.0)),
                ("line_items[0].description", text("ES CONTOH")),
                ("line_items[0].amount", FieldValue::Number(20_000.0)),
                ("line_items[1].description", text("ROTI SPESIMEN")),
                ("line_items[1].amount", text("GRATIS")),
                ("total", FieldValue::Number(20_000.0)),
            ]
        );
    }
}
