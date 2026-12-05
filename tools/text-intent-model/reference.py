#!/usr/bin/env python3
"""Integer-only reference for the P4 text intent model.

    python3 tools/text-intent-model/reference.py "最晚迟了多久才醒？"
    python3 tools/text-intent-model/reference.py --check-golden

The second form compares every committed golden vector against the integer
pipeline and exits non-zero on any score or class mismatch.
"""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path

from intent_model import Model, normalize_text

DEFAULT_MODEL = (
    Path(__file__).resolve().parent.parent.parent
    / "apps/arceos/p4-model-demo/model/intent_model.bin"
)
DEFAULT_GOLDEN = DEFAULT_MODEL.with_name("golden_vectors.json")


def load_model(path: Path) -> tuple[Model, str]:
    data = path.read_bytes()
    return Model.from_bytes(data), hashlib.sha256(data).hexdigest()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("text", nargs="?", help="UTF-8 sentence to classify")
    parser.add_argument("--model", type=Path, default=DEFAULT_MODEL)
    parser.add_argument("--golden", type=Path, default=DEFAULT_GOLDEN)
    parser.add_argument(
        "--check-golden", action="store_true", help="verify all golden vectors"
    )
    args = parser.parse_args()

    model, sha = load_model(args.model)

    if args.check_golden:
        golden = json.loads(args.golden.read_text(encoding="utf-8"))
        failures = 0
        header = {
            "model_sha256": sha,
            "features": model.features,
            "max_n": model.max_n,
            "classes": model.classes,
            "scale": model.scale,
            "unknown_margin": model.unknown_margin,
        }
        for key, want in header.items():
            if golden.get(key) != want:
                failures += 1
                print(f"HEADER MISMATCH {key}: got {golden.get(key)!r}, want {want!r}")
        for vector in golden["vectors"]:
            intent, scores, _ = model.classify(vector["text"])
            if intent != vector["expected"] or scores != vector["scores"]:
                failures += 1
                print(
                    f"MISMATCH {vector['text']!r}: "
                    f"got {intent} {scores}, want {vector['expected']} {vector['scores']}"
                )
        print(f"golden vectors: {len(golden['vectors'])} checked, {failures} mismatches")
        return 1 if failures else 0

    if args.text is None:
        parser.error("provide a sentence or --check-golden")

    intent, scores, margin = model.classify(args.text)
    print(
        json.dumps(
            {
                "text": args.text,
                "normalized": normalize_text(args.text),
                "intent": intent,
                "scores": scores,
                "margin": margin,
            },
            ensure_ascii=False,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
