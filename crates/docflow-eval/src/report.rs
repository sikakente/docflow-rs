//! Eval results, as JSON for machines and Markdown for people.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::time::Duration;

use anyhow::Context;
use docflow_core::{Confidence, FieldValue};
use serde::Serialize;

use crate::calibration::Calibration;
use crate::replay;
use crate::score::{Counts, Outcome};

/// Mistakes listed in the Markdown report. The JSON has all of them.
const MAX_MISTAKES: usize = 50;

/// The README section that holds the latest real-model results.
const README_START: &str = "<!-- eval-results:start -->";
const README_END: &str = "<!-- eval-results:end -->";

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub dataset: String,
    /// As reported by the model server.
    pub model: String,
    pub cases: u32,
    /// Pages the extractor returned an error for.
    pub failed: Vec<FailedCase>,
    pub kind_accuracy: Option<f64>,
    /// Share of pages with the right kind and every scored slot right.
    pub document_accuracy: Option<f64>,
    pub overall: Metrics,
    pub fields: BTreeMap<String, Metrics>,
    pub calibration: Calibration,
    pub latency: Latency,
    pub mistakes: Vec<Mistake>,
}

/// Counts and the ratios derived from them, both in the JSON.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Metrics {
    #[serde(flatten)]
    pub counts: Counts,
    pub precision: Option<f64>,
    pub recall: Option<f64>,
    pub exact_match: Option<f64>,
}

impl From<Counts> for Metrics {
    fn from(counts: Counts) -> Self {
        Self {
            counts,
            precision: counts.precision(),
            recall: counts.recall(),
            exact_match: counts.exact_match(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FailedCase {
    pub case: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Mistake {
    pub case: String,
    pub field: String,
    pub outcome: Outcome,
    pub confidence: Option<Confidence>,
    pub expected: Option<FieldValue>,
    pub predicted: Option<FieldValue>,
}

/// Seconds per page, one page at a time.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Latency {
    pub p50_secs: Option<f64>,
    pub p95_secs: Option<f64>,
}

impl Latency {
    #[must_use]
    pub fn new(mut samples: Vec<Duration>) -> Self {
        samples.sort_unstable();
        // Nearest rank: the smallest sample with `percent` of them at or below.
        let percentile = |percent: usize| {
            let rank = (samples.len() * percent).div_ceil(100);
            samples.get(rank.checked_sub(1)?).map(Duration::as_secs_f64)
        };
        Self {
            p50_secs: percentile(50),
            p95_secs: percentile(95),
        }
    }
}

impl Report {
    #[must_use]
    pub fn to_markdown(&self) -> String {
        let mut out = String::from("# Eval report\n\n");
        if self.model == replay::MODEL {
            out.push_str(
                "> Recorded answers, not a live model. This checks the pipeline only.\n\n",
            );
        }
        // Writing to a string can't fail.
        let _ = self.write(&mut out);
        out
    }

    fn write(&self, out: &mut String) -> std::fmt::Result {
        self.write_summary(out)?;
        self.write_calibration(out)?;
        if !self.failed.is_empty() {
            writeln!(out, "\n## Pages that failed\n")?;
            for failed in &self.failed {
                writeln!(out, "- `{}`: {}", failed.case, cell(&failed.error))?;
            }
        }
        if !self.mistakes.is_empty() {
            writeln!(out, "\n## Mistakes\n")?;
            writeln!(
                out,
                "| Page | Field | Outcome | Confidence | Expected | Got |"
            )?;
            writeln!(out, "|---|---|---|---|---|---|")?;
            for m in self.mistakes.iter().take(MAX_MISTAKES) {
                writeln!(
                    out,
                    "| {} | `{}` | {} | {} | {} | {} |",
                    m.case,
                    cell(&m.field),
                    format!("{:?}", m.outcome).to_lowercase(),
                    m.confidence
                        .map_or("–".into(), |c| format!("{:.2}", c.value())),
                    value(m.expected.as_ref()),
                    value(m.predicted.as_ref()),
                )?;
            }
            if self.mistakes.len() > MAX_MISTAKES {
                let more = self.mistakes.len() - MAX_MISTAKES;
                writeln!(out, "\n…and {more} more in the JSON report.")?;
            }
        }
        Ok(())
    }

    /// The headline and per-field tables, shared by the report and the README.
    fn write_summary(&self, out: &mut String) -> std::fmt::Result {
        writeln!(
            out,
            "Model `{}` on `{}`: {} pages, {} failed.\n",
            self.model,
            self.dataset,
            self.cases,
            self.failed.len()
        )?;
        writeln!(
            out,
            "Exact match **{}**, documents fully right **{}**, kind right **{}**. \
             Latency p50 {}, p95 {}.\n",
            percent(self.overall.exact_match),
            percent(self.document_accuracy),
            percent(self.kind_accuracy),
            secs(self.latency.p50_secs),
            secs(self.latency.p95_secs),
        )?;
        writeln!(
            out,
            "| Field | Labelled | Precision | Recall | Exact match |"
        )?;
        writeln!(out, "|---|--:|--:|--:|--:|")?;
        let all = [("**All**".to_owned(), &self.overall)];
        let fields = self
            .fields
            .iter()
            .map(|(k, v)| (format!("`{}`", cell(k)), v));
        for (name, m) in fields.chain(all) {
            writeln!(
                out,
                "| {name} | {} | {} | {} | {} |",
                m.counts.labelled(),
                percent(m.precision),
                percent(m.recall),
                percent(m.exact_match),
            )?;
        }
        Ok(())
    }

    fn write_calibration(&self, out: &mut String) -> std::fmt::Result {
        let calibration = &self.calibration;
        writeln!(out, "\n## Calibration\n")?;
        writeln!(
            out,
            "| Confidence | Fields | Mean confidence | Accuracy |\n|---|--:|--:|--:|"
        )?;
        for b in &calibration.buckets {
            writeln!(
                out,
                "| {:.2} to {:.2} | {} | {} | {} |",
                b.from,
                b.to,
                b.fields,
                percent(b.mean_confidence),
                percent(b.accuracy)
            )?;
        }
        writeln!(out, "\n## Auto-approve threshold\n")?;
        writeln!(
            out,
            "| Threshold | Skip review | Wrong, unreviewed | Accuracy | 95% low |\n|---|--:|--:|--:|--:|"
        )?;
        for t in &calibration.thresholds {
            writeln!(
                out,
                "| {:.2} | {} ({}) | {} | {} | {} |",
                t.threshold,
                t.approved,
                percent(t.coverage),
                t.wrong_approved,
                percent(t.accuracy),
                percent(t.accuracy_low)
            )?;
        }
        let target = percent(Some(calibration.target_accuracy));
        match calibration.recommended {
            Some(threshold) => writeln!(
                out,
                "\nLowest threshold with at least {target} accuracy at the low end of the interval: \
                 `DOCFLOW_AUTO_APPROVE_CONFIDENCE={threshold}`."
            ),
            None => writeln!(
                out,
                "\nNo threshold is shown to reach {target} accuracy. Either the model isn't good \
                 enough or there are too few fields to tell; keep the current setting."
            ),
        }
    }

    /// Replaces the results section of a README, leaving the rest alone.
    pub fn update_readme(&self, readme: &str) -> anyhow::Result<String> {
        let (before, rest) = readme
            .split_once(README_START)
            .with_context(|| format!("the README has no {README_START} marker"))?;
        let (_, after) = rest
            .split_once(README_END)
            .with_context(|| format!("the README has no {README_END} marker"))?;
        let mut section = String::new();
        self.write_summary(&mut section)?;
        match self.calibration.recommended {
            Some(t) => writeln!(
                section,
                "\nAuto-approve threshold supported by this run: {t}."
            )?,
            None => writeln!(
                section,
                "\nThis run is not enough to justify an auto-approve threshold."
            )?,
        }
        Ok(format!(
            "{before}{README_START}\n{section}{README_END}{after}"
        ))
    }
}

fn percent(value: Option<f64>) -> String {
    value.map_or("–".into(), |v| format!("{:.1}%", v * 100.0))
}

fn secs(value: Option<f64>) -> String {
    value.map_or("–".into(), |v| format!("{v:.1} s"))
}

fn value(value: Option<&FieldValue>) -> String {
    match value {
        None => "–".into(),
        Some(FieldValue::Text(text)) => cell(text),
        Some(FieldValue::Date(date)) => date.to_string(),
        Some(FieldValue::Number(number)) => number.to_string(),
        Some(FieldValue::Money {
            amount_minor,
            currency,
        }) => format!("{amount_minor} {} (minor units)", cell(currency)),
    }
}

/// Model output goes into a table, so it must not break out of its cell.
fn cell(text: &str) -> String {
    text.replace('|', "\\|").replace(['\n', '\r'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> Report {
        Report {
            dataset: "d".into(),
            model: "test-vlm".into(),
            cases: 1,
            failed: vec![],
            kind_accuracy: Some(1.0),
            document_accuracy: Some(0.0),
            overall: Counts::default().into(),
            fields: BTreeMap::new(),
            calibration: Calibration::new(&[], 0.95),
            latency: Latency::new(vec![Duration::from_secs(2), Duration::from_secs(4)]),
            mistakes: vec![Mistake {
                case: "p".into(),
                field: "merchant".into(),
                outcome: Outcome::Wrong,
                confidence: None,
                expected: Some(FieldValue::Text("a|b\nc".into())),
                predicted: None,
            }],
        }
    }

    #[test]
    fn values_cannot_break_the_table() {
        assert!(report().to_markdown().contains("| a\\|b c | – |"));
    }

    #[test]
    fn latency_uses_nearest_rank() {
        let latency = report().latency;
        assert_eq!(latency.p50_secs, Some(2.0));
        assert_eq!(latency.p95_secs, Some(4.0));
        assert_eq!(Latency::new(vec![]).p50_secs, None);
    }

    #[test]
    fn only_the_marked_readme_section_changes() {
        let readme = format!("intro\n{README_START}\nplaceholder\n{README_END}\noutro\n");
        let updated = report().update_readme(&readme).unwrap();
        assert!(
            updated.starts_with("intro\n") && updated.ends_with(&format!("{README_END}\noutro\n"))
        );
        assert!(updated.contains("test-vlm") && !updated.contains("placeholder"));
        // Running it again replaces the section instead of adding to it.
        assert_eq!(report().update_readme(&updated).unwrap(), updated);
        assert!(report().update_readme("no markers").is_err());
    }
}
