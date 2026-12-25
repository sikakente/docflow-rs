//! Runs an extractor over cases and gathers the results.

use std::collections::BTreeMap;
use std::time::Instant;

use docflow_extract::Extractor;

use crate::calibration::Calibration;
use crate::label::Case;
use crate::report::{FailedCase, Latency, Mistake, Report};
use crate::score::{Counts, FieldScore, Outcome, group, ratio, score};

/// Scores `extractor` on every case, one page at a time.
///
/// Pages are read without a kind hint, as the worker does, so classification
/// is tested too. A page the extractor fails on scores as if nothing was
/// found: a model that times out on hard pages must not look better for it.
pub async fn evaluate(
    extractor: &dyn Extractor,
    cases: &[Case],
    dataset: &str,
    target_accuracy: f64,
) -> Report {
    let mut overall = Counts::default();
    let mut fields: BTreeMap<String, Counts> = BTreeMap::new();
    let mut samples = Vec::new();
    let mut mistakes = Vec::new();
    let mut failed = Vec::new();
    let mut latencies = Vec::new();
    let mut model = None;
    let (mut right_kinds, mut right_documents, mut total) = (0, 0, 0);

    for case in cases {
        total += 1;
        let started = Instant::now();
        let result = extractor.extract(&case.page, None).await;
        latencies.push(started.elapsed());

        let (same_kind, scores) = match result {
            Ok(extraction) => {
                let same_kind = extraction.kind == case.label.kind;
                let scores = score(&case.label, &extraction.fields);
                model.get_or_insert(extraction.model);
                (same_kind, scores)
            }
            Err(error) => {
                failed.push(FailedCase {
                    case: case.id.clone(),
                    error: error.to_string(),
                });
                (false, score(&case.label, &[]))
            }
        };

        right_kinds += u32::from(same_kind);
        let all_right = scores.iter().all(|s| s.outcome == Outcome::Correct);
        right_documents += u32::from(same_kind && all_right);
        for score in scores {
            overall.add(score.outcome);
            fields
                .entry(group(&score.name))
                .or_default()
                .add(score.outcome);
            if let Some(confidence) = score.confidence {
                samples.push((confidence, score.outcome == Outcome::Correct));
            }
            if score.outcome != Outcome::Correct {
                mistakes.push(mistake(&case.id, score));
            }
        }
    }

    Report {
        dataset: dataset.into(),
        model: model.unwrap_or_else(|| "unknown".into()),
        cases: total,
        failed,
        kind_accuracy: ratio(right_kinds, total),
        document_accuracy: ratio(right_documents, total),
        overall: overall.into(),
        fields: fields.into_iter().map(|(k, v)| (k, v.into())).collect(),
        calibration: Calibration::new(&samples, target_accuracy),
        latency: Latency::new(latencies),
        mistakes,
    }
}

fn mistake(case: &str, score: FieldScore) -> Mistake {
    Mistake {
        case: case.into(),
        field: score.name,
        outcome: score.outcome,
        confidence: score.confidence,
        expected: score.expected,
        predicted: score.predicted,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::baseline::Baseline;
    use crate::{evaluate, label, replay};

    /// The numbers here are worked out by hand from the mistakes written into
    /// `fixtures/model-outputs`, so a scoring bug can't hide in the baseline.
    #[tokio::test]
    async fn replayed_fixtures_score_as_expected() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
        let cases = label::load_dir(&root.join("receipts")).unwrap();
        let extractor = replay::extractor(&root.join("model-outputs"), &cases).unwrap();

        let report = evaluate(&extractor, &cases, "fixtures/receipts", 0.95).await;

        // 13 + 16 + 13 + 10 labelled values. Three are misread (total, a
        // description, a date) and one line item (three values) is skipped.
        let counts = report.overall.counts;
        assert_eq!(counts.labelled(), 52);
        assert_eq!((counts.correct, counts.wrong), (46, 3));
        assert_eq!((counts.missing, counts.spurious), (3, 0));
        assert_eq!(report.kind_accuracy, Some(1.0));
        assert_eq!(report.document_accuracy, Some(2.0 / 4.0));
        // The misread date has confidence 0.91, so 0.9 lets it through.
        let at_090 = &report.calibration.thresholds[5];
        assert_eq!(at_090.wrong_approved, 1);

        let baseline: Baseline = label::read_json(&root.join("eval-baseline.json")).unwrap();
        baseline.check(&report).unwrap();
    }

    #[tokio::test]
    async fn a_failed_page_counts_as_nothing_found() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
        let cases = label::load_dir(&root.join("receipts")).unwrap();
        let extractor = replay::extractor(&root.join("model-outputs"), &cases)
            .unwrap()
            .failing(1);

        let report = evaluate(&extractor, &cases, "fixtures/receipts", 0.95).await;

        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.overall.counts.labelled(), 52);
        assert_eq!(report.overall.counts.missing, 3 + 13);
    }
}
