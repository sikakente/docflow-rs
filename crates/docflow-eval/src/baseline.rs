//! The regression gate: fail when exact match drops below a committed score.

use anyhow::{bail, ensure};
use serde::{Deserialize, Serialize};

use crate::report::Report;

/// Committed as `fixtures/eval-baseline.json`. Counts rather than a rounded
/// percentage, so there is no tolerance to hide a regression in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Baseline {
    pub dataset: String,
    pub model: String,
    pub cases: u32,
    /// Slots with a labelled value.
    pub labelled: u32,
    pub correct: u32,
    /// Slots the model invented. They lower exact match.
    pub spurious: u32,
}

impl Baseline {
    #[must_use]
    pub fn from_report(report: &Report) -> Self {
        let counts = report.overall.counts;
        Self {
            dataset: report.dataset.clone(),
            model: report.model.clone(),
            cases: report.cases,
            labelled: counts.labelled(),
            correct: counts.correct,
            spurious: counts.spurious,
        }
    }

    /// Errors if `report` scores lower, or if it measured something else.
    /// Scores on different data can't be compared: deleting the hardest
    /// fixture would raise the score.
    pub fn check(&self, report: &Report) -> anyhow::Result<()> {
        let now = Self::from_report(report);
        ensure!(
            (&now.dataset, &now.model, now.cases, now.labelled)
                == (&self.dataset, &self.model, self.cases, self.labelled),
            "the eval changed, so the baseline no longer applies (was {self:?}, now {now:?}); \
             if that is intended, run `make eval-baseline` and commit the result"
        );
        if now.exact_match() < self.exact_match() {
            bail!(
                "exact match dropped from {:.4} to {:.4}: {} of {} right (was {}), {} invented (was {})",
                self.exact_match(),
                now.exact_match(),
                now.correct,
                now.labelled,
                self.correct,
                now.spurious,
                self.spurious,
            );
        }
        Ok(())
    }

    fn exact_match(&self) -> f64 {
        f64::from(self.correct) / f64::from((self.labelled + self.spurious).max(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calibration::Calibration;
    use crate::report::{Latency, Metrics};
    use crate::score::Counts;

    fn report(correct: u32, missing: u32, spurious: u32) -> Report {
        let counts = Counts {
            correct,
            wrong: 0,
            missing,
            spurious,
        };
        Report {
            dataset: "d".into(),
            model: "m".into(),
            cases: 1,
            failed: vec![],
            kind_accuracy: None,
            document_accuracy: None,
            overall: Metrics::from(counts),
            fields: std::collections::BTreeMap::new(),
            calibration: Calibration::new(&[], 0.95),
            latency: Latency::new(vec![]),
            mistakes: vec![],
        }
    }

    #[test]
    fn fails_on_a_lower_score_and_passes_on_a_higher_one() {
        let baseline = Baseline::from_report(&report(8, 2, 0));
        assert!(baseline.check(&report(8, 2, 0)).is_ok());
        assert!(baseline.check(&report(9, 1, 0)).is_ok());
        assert!(baseline.check(&report(7, 3, 0)).is_err());
        // Same values found, but one more invented.
        assert!(baseline.check(&report(8, 2, 1)).is_err());
    }

    #[test]
    fn refuses_to_compare_different_data() {
        let baseline = Baseline::from_report(&report(8, 2, 0));
        let error = baseline.check(&report(8, 0, 0)).unwrap_err();
        assert!(error.to_string().contains("make eval-baseline"), "{error}");
    }
}
