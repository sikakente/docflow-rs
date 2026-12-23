#!/usr/bin/env python3
"""Download one split of CORD v2 for docflow-eval.

CORD (https://github.com/clovaai/cord, CC BY 4.0) is hosted on Hugging Face as
Parquet. This writes it as image/<id>.png and json/<id>.json, the layout that
`docflow-eval run --format cord` reads. The output goes under data/, which is
gitignored: don't commit dataset files.

Run from the repo root:
    pip install datasets pillow
    python3 scripts/fetch-cord.py [test|validation|train]
"""

import json
import sys
from pathlib import Path

from datasets import load_dataset


def main():
    split = sys.argv[1] if len(sys.argv) > 1 else "test"
    out = Path("data/cord") / split
    (out / "image").mkdir(parents=True, exist_ok=True)
    (out / "json").mkdir(parents=True, exist_ok=True)
    rows = load_dataset("naver-clova-ix/cord-v2", split=split, streaming=True)
    count = 0
    for index, row in enumerate(rows):
        name = f"receipt_{index:05}"
        row["image"].convert("RGB").save(out / "image" / f"{name}.png")
        # A JSON string, holding `valid_line` as in the original release.
        annotation = json.loads(row["ground_truth"])
        (out / "json" / f"{name}.json").write_text(json.dumps(annotation, ensure_ascii=False))
        count += 1
    print(f"wrote {count} receipts to {out}")


if __name__ == "__main__":
    main()
