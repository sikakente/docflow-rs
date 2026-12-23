# 0006. Field-level evals with a baseline gate

- Status: accepted
- Date: 2026-12-21

## Context

A prompt, schema or model change can make extraction worse without breaking a test. "Does it look right?" on a few pages doesn't scale, and the auto-approve threshold decides how many wrong values skip review, so it needs evidence. CI has no GPU, and real documents can't go in the repository.

## Decision

A `docflow-eval` crate scores any `Extractor` against labelled pages.

- **One outcome per field slot**, with exact match over every slot as the headline. A wrong value lowers both precision and recall. Invented values count against exact match, which plain recall would hide.
- **Line items are aligned, not matched by index.** Rows are paired in order to maximise agreeing values (a weighted longest common subsequence). By index, one skipped line makes every later line wrong.
- **The threshold needs statistical support.** A threshold is recommended only if the lower bound of the 95% Wilson interval for its accuracy reaches the target. "40 out of 40" is not proof of 95%, and the report says there isn't enough data rather than suggesting a number.
- **CI replays recorded answers.** They go through the real parser into the `FakeExtractor`, so the job is deterministic and covers the schema, normaliser and scorer. The answers contain deliberate mistakes, so the score can move both ways. The baseline stores counts, not a rounded percentage, and doesn't apply if the dataset changed: deleting the hardest fixture must not look like progress.
- **Replayed results are never published as model results.** `--update-readme` refuses anything but a live model.
- **Only reviewed fields are truth.** When corrections are exported, fields nobody reviewed are marked `verified: false`. They help line up rows but aren't scored. Scoring them would reward a model for agreeing with the model that produced them.

## Consequences

- The gate catches pipeline regressions, not model regressions. Those need `make eval-model` against a GPU, run by hand for now.
- Exact text matching is strict: `Café` and `Cafe` differ. That is right for data that gets booked, but understates a model's usefulness for search.
- Exported corrections lean towards documents the model found hard, since confident fields are rarely reviewed. They are good regression tests and a biased estimate of overall accuracy.
- Reviewers can't add a field the model missed, so exported labels can't measure missing fields.
- Confidence is what the model says about itself. Log-probabilities from vLLM may be better calibrated, and could be compared with the same table.
