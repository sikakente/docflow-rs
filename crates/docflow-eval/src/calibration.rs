//! Does a confidence of 0.9 mean right 90% of the time?
//!
//! Fields at or above `DOCFLOW_AUTO_APPROVE_CONFIDENCE` skip human review, so
//! that number decides how many wrong values reach the books. Models are
//! often sure and wrong, so the threshold has to come from measured accuracy.
//!
//! Missing fields are not here: with no prediction there is no confidence.
//! Recall in the field table covers them.

use docflow_core::Confidence;
use serde::Serialize;

use crate::score::ratio;

/// Bucket edges. Finer near the top, where thresholds are chosen.
const EDGES: [f32; 7] = [0.0, 0.5, 0.7, 0.8, 0.9, 0.95, 1.0];
const THRESHOLDS: [f32; 9] = [0.5, 0.6, 0.7, 0.8, 0.85, 0.9, 0.95, 0.97, 0.99];

/// One prediction: how sure the model was, and whether it was right.
pub type Sample = (Confidence, bool);

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Calibration {
    pub buckets: Vec<Bucket>,
    pub thresholds: Vec<Threshold>,
    /// The accuracy that auto-approved fields must reach.
    pub target_accuracy: f64,
    /// The lowest threshold whose fields reach the target even at the low end
    /// of the confidence interval. `None` when no threshold does, which with
    /// a small dataset usually means too little data rather than a bad model.
    pub recommended: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Bucket {
    pub from: f32,
    /// Exclusive, except in the last bucket.
    pub to: f32,
    pub fields: u32,
    pub mean_confidence: Option<f64>,
    pub accuracy: Option<f64>,
}

/// What would happen with auto-approval at `threshold`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Threshold {
    pub threshold: f32,
    pub approved: u32,
    /// Wrong or invented values that would skip review.
    pub wrong_approved: u32,
    /// Share of predictions that would skip review.
    pub coverage: Option<f64>,
    pub accuracy: Option<f64>,
    /// Low end of the 95% confidence interval for `accuracy`.
    pub accuracy_low: Option<f64>,
}

impl Calibration {
    #[must_use]
    pub fn new(samples: &[Sample], target_accuracy: f64) -> Self {
        let buckets = EDGES
            .windows(2)
            .map(|edge| bucket(samples, edge[0], edge[1]))
            .collect();
        let thresholds: Vec<_> = THRESHOLDS
            .iter()
            .map(|&threshold| at_threshold(samples, threshold))
            .collect();
        let recommended = thresholds
            .iter()
            .find(|t| t.accuracy_low.is_some_and(|low| low >= target_accuracy))
            .map(|t| t.threshold);
        Self {
            buckets,
            thresholds,
            target_accuracy,
            recommended,
        }
    }
}

fn bucket(samples: &[Sample], from: f32, to: f32) -> Bucket {
    let last = to >= 1.0;
    let (mut fields, mut correct, mut sum) = (0, 0, 0.0);
    for (confidence, right) in samples {
        let value = confidence.value();
        if value >= from && (value < to || last) {
            fields += 1;
            correct += u32::from(*right);
            sum += f64::from(value);
        }
    }
    Bucket {
        from,
        to,
        fields,
        mean_confidence: (fields > 0).then(|| sum / f64::from(fields)),
        accuracy: ratio(correct, fields),
    }
}

fn at_threshold(samples: &[Sample], threshold: f32) -> Threshold {
    let (mut approved, mut correct, mut total) = (0, 0, 0);
    for (confidence, right) in samples {
        total += 1;
        if confidence.value() >= threshold {
            approved += 1;
            correct += u32::from(*right);
        }
    }
    Threshold {
        threshold,
        approved,
        wrong_approved: approved - correct,
        coverage: ratio(approved, total),
        accuracy: ratio(correct, approved),
        accuracy_low: wilson_low(correct, approved),
    }
}

/// The lower bound of the Wilson score interval at 95%. Ten out of ten is not
/// proof of 100%: this gives 0.72 for it, and 0.96 for a hundred out of a
/// hundred, so a small sample can't justify a lax threshold.
fn wilson_low(correct: u32, total: u32) -> Option<f64> {
    const Z: f64 = 1.96;
    let p = ratio(correct, total)?;
    let n = f64::from(total);
    let z2 = Z * Z;
    let centre = p + z2 / (2.0 * n);
    let spread = Z * (p * (1.0 - p) / n + z2 / (4.0 * n * n)).sqrt();
    Some((centre - spread) / (1.0 + z2 / n))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(confidence: f32, right: usize, wrong: usize) -> Vec<Sample> {
        let confidence = Confidence::new(confidence).unwrap();
        let mut samples = vec![(confidence, true); right];
        samples.extend(vec![(confidence, false); wrong]);
        samples
    }

    #[test]
    fn wilson_bound_matches_published_values() {
        let near = |a: Option<f64>, b: f64| (a.unwrap() - b).abs() < 0.001;
        assert!(near(wilson_low(10, 10), 0.722));
        assert!(near(wilson_low(100, 100), 0.963));
        assert!(near(wilson_low(81, 100), 0.722));
        assert_eq!(wilson_low(0, 0), None);
    }

    #[test]
    fn buckets_cover_every_confidence_once() {
        let all: Vec<_> = [0.0, 0.5, 0.899, 0.9, 0.95, 1.0]
            .into_iter()
            .flat_map(|c| samples(c, 1, 0))
            .collect();
        let calibration = Calibration::new(&all, 0.95);
        let counts: Vec<_> = calibration.buckets.iter().map(|b| b.fields).collect();
        assert_eq!(counts, [1, 1, 0, 1, 1, 2]);
    }

    #[test]
    fn recommends_the_lowest_threshold_the_data_supports() {
        let mut data = samples(0.75, 60, 40);
        data.extend(samples(0.92, 200, 1));
        assert_eq!(Calibration::new(&data, 0.95).recommended, Some(0.8));

        // All correct, but too few to prove 95%.
        let few = Calibration::new(&samples(0.99, 40, 0), 0.95);
        assert_eq!(few.recommended, None);
        assert_eq!(few.thresholds[0].accuracy, Some(1.0));
    }
}
