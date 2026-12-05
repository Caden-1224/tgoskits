#!/usr/bin/env python3
"""Train, quantize and export the fixed-input intent model used by P4.

Run from the repository root:

    python3 tools/text-intent-model/train.py

The export directory contains ``intent_model.bin`` (compact target payload),
``intent_model.json`` (same header/weights after the f32 round-trip),
``golden_vectors.json`` (target parity vectors with integer scores) and
``training_report.json``.  Nothing is written unless every gate passes; an
existing payload with a different SHA-256 is only replaced with ``--force``.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import sys

from intent_model import (
    CLASSES,
    MODEL_LIMIT_BYTES,
    OTHER,
    UNKNOWN,
    WORK_BUFFER_LIMIT_BYTES,
    Model,
    evaluate,
    feature_indices,
    load_jsonl,
    normalize_text,
    quantize,
    train_float,
)

HERE = Path(__file__).resolve().parent
DEFAULT_OUT = HERE.parent.parent / "apps/arceos/p4-model-demo/model"

# Fixed edge cases whose semantic verdict must match.  These are not part of the
# training or holdout files; they exercise rejection and a near-128-byte line.
SEMANTIC_EDGE = (
    {"text": "醒醒该起床了", "intent": OTHER},
    {"text": "多久没睡了", "intent": OTHER},
    {"text": "会议延迟了", "intent": OTHER},
    {
        "text": "任务最晚什么时候被唤醒 从定时器到期到任务恢复运行的最大延迟是多少 超期几次",
        "intent": "wake",
    },
)

# Parity-only vectors: their expected value is whatever the integer pipeline
# produces, so they pin collisions and long lines without claiming semantics.
PARITY_EDGE = (
    "唤醒延迟抢占推理超时样本计数任务睡眠恢复唤醒延迟抢占推理超时样本计数任务睡眠恢复",
)
OVERLAP_LIMIT = 0.5


def semantic_want(row: dict) -> str:
    return UNKNOWN if row["intent"] == OTHER else row["intent"]


def golden_vectors(model: Model, rows: list[dict]) -> tuple[list[dict], list[dict]]:
    """Return (vectors, misses); do not silently drop semantic misses."""
    vectors = []
    misses = []
    tagged = [(row, "holdout") for row in rows]
    tagged += [(row, "semantic_edge") for row in SEMANTIC_EDGE]
    for row, kind in tagged:
        want = semantic_want(row)
        got, scores, _ = model.classify(row["text"])
        if got != want:
            misses.append({"text": row["text"], "want": want, "got": got})
            continue
        vectors.append(
            {"text": row["text"], "kind": kind, "expected": got, "scores": scores}
        )
    for text in PARITY_EDGE:
        got, scores, _ = model.classify(text)
        vectors.append(
            {"text": text, "kind": "parity", "expected": got, "scores": scores}
        )
    vectors.sort(key=lambda v: (v["kind"], v["expected"], v["text"]))
    return vectors, misses


def max_active_features(rows: list[dict]) -> int:
    return max(len(feature_indices(row["text"])) for row in rows)


def char_bigrams(text: str) -> set[str]:
    text = normalize_text(text)
    return {text[i : i + 2] for i in range(len(text) - 1)}


def max_holdout_overlap(holdout: list[dict], train: list[dict]) -> float:
    train_sets = [char_bigrams(row["text"]) for row in train]
    worst = 0.0
    for row in holdout:
        held = char_bigrams(row["text"])
        for other in train_sets:
            union = len(held | other)
            if union:
                worst = max(worst, len(held & other) / union)
    return worst


def min_margin(model: Model, vectors: list[dict]) -> int:
    margins = [
        model.classify(v["text"])[2]
        for v in vectors
        if v["kind"] != "parity" and v["expected"] != UNKNOWN
    ]
    return min(margins) if margins else 0


def write_atomic(path: Path, data: bytes) -> None:
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_bytes(data)
    os.replace(tmp, path)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--data", type=Path, default=HERE / "data")
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    parser.add_argument("--seed", type=int, default=20261205)
    parser.add_argument("--epochs", type=int, default=800)
    parser.add_argument("--lr", type=float, default=0.5)
    parser.add_argument("--l2", type=float, default=1e-4)
    parser.add_argument("--unknown-margin", type=int, default=45)
    parser.add_argument(
        "--force", action="store_true", help="replace artifacts with a different SHA"
    )
    args = parser.parse_args()

    train_rows = load_jsonl(args.data / "train.jsonl")
    holdout_rows = load_jsonl(args.data / "holdout.jsonl")

    weights, biases = train_float(
        train_rows, epochs=args.epochs, lr=args.lr, l2=args.l2, seed=args.seed
    )
    model = quantize(weights, biases, unknown_margin=args.unknown_margin)
    payload = model.to_bytes()
    # Use the exact round-tripped model so JSON, golden header and binary agree.
    exported = Model.from_bytes(payload)

    train_eval = evaluate(exported, train_rows)
    holdout_eval = evaluate(exported, holdout_rows)

    # Target-side work buffer for a 128-character line: char array (512 B),
    # feature bitmap (128 B at 1024 features), n-gram scratch (3 chars * 4 B +
    # length byte = 13 B) and one logit per class (12 B).
    char_buffer = 128 * 4
    feature_bitmap = (exported.features + 7) // 8
    ngram_scratch = exported.max_n * 4 + 1
    logits = len(exported.classes) * 4
    work_buffer_upper = char_buffer + feature_bitmap + ngram_scratch + logits

    edge_texts = [row["text"] for row in SEMANTIC_EDGE] + list(PARITY_EDGE)
    active_peak = max_active_features(train_rows + holdout_rows)
    active_peak = max(active_peak, max(len(feature_indices(text)) for text in edge_texts))

    vectors, misses = golden_vectors(exported, holdout_rows)
    sha = hashlib.sha256(payload).hexdigest()
    golden = {
        "comment": "expected is the integer-pipeline verdict; scores are int32 logits",
        "model_sha256": sha,
        "features": exported.features,
        "max_n": exported.max_n,
        "classes": exported.classes,
        "scale": exported.scale,
        "unknown_margin": exported.unknown_margin,
        "vectors": vectors,
    }

    calibration_margins = [
        exported.classify(row["text"])[2] for row in SEMANTIC_EDGE if row["intent"] == OTHER
    ]
    report = {
        "model_version": exported.version,
        "seed": args.seed,
        "epochs": args.epochs,
        "learning_rate": args.lr,
        "l2": args.l2,
        "python_version": sys.version.split()[0],
        "platform": platform.platform(),
        "train_rows": len(train_rows),
        "holdout_rows": len(holdout_rows),
        "features": exported.features,
        "max_n": exported.max_n,
        "classes": exported.classes,
        "quantization_scale": exported.scale,
        "unknown_margin": exported.unknown_margin,
        "calibration_margins": calibration_margins,
        "min_known_margin": min_margin(exported, vectors),
        "max_holdout_overlap": max_holdout_overlap(holdout_rows, train_rows),
        "train_eval": train_eval,
        "holdout_eval": holdout_eval,
        "golden_vectors": len(vectors),
        "golden_expected": len(holdout_rows) + len(SEMANTIC_EDGE) + len(PARITY_EDGE),
        "semantic_misses": misses,
        "weights_bytes": len(payload),
        "weights_limit_bytes": MODEL_LIMIT_BYTES,
        "work_buffer_upper_bytes": work_buffer_upper,
        "work_buffer_limit_bytes": WORK_BUFFER_LIMIT_BYTES,
        "max_active_features_seen": active_peak,
        "sha256": sha,
    }

    print(f"model bytes: {len(payload)} (limit {MODEL_LIMIT_BYTES})")
    print(f"work buffer upper bound: {work_buffer_upper} B (limit {WORK_BUFFER_LIMIT_BYTES})")
    print(f"max active features seen: {active_peak}")
    print(f"max holdout/train bigram overlap: {report['max_holdout_overlap']:.3f}")
    print(f"sha256: {sha}")
    print(
        "holdout: {correct}/{total} correct".format(
            correct=holdout_eval["correct"], total=holdout_eval["total"]
        )
    )
    for intent, stats in holdout_eval["per_intent"].items():
        print(f"  {intent}: {stats['correct']}/{stats['total']}")
        for miss in stats["misses"]:
            print(f"    MISS {miss['text']!r} -> {miss['got']}")
    for miss in misses:
        print(f"  EDGE MISS {miss['text']!r}: want {miss['want']}, got {miss['got']}")
    print(f"golden vectors: {len(vectors)} (expected {report['golden_expected']})")
    print(
        "min known margin: {} (unknown_margin {})".format(
            report["min_known_margin"], exported.unknown_margin
        )
    )

    ok = (
        not misses
        and holdout_eval["correct"] == holdout_eval["total"]
        and len(payload) <= MODEL_LIMIT_BYTES
        and work_buffer_upper <= WORK_BUFFER_LIMIT_BYTES
        and report["max_holdout_overlap"] <= OVERLAP_LIMIT
        and report["min_known_margin"] - exported.unknown_margin >= 2
    )
    if not ok:
        print("FAILED: refusing to write a model that misses a gate")
        return 1

    old_report = args.out / "training_report.json"
    if old_report.exists() and not args.force:
        old_sha = json.loads(old_report.read_text(encoding="utf-8")).get("sha256")
        if old_sha and old_sha != sha:
            print(
                "FAILED: export SHA differs from the committed baseline "
                f"({old_sha} -> {sha}); rerun with --force if this is intentional"
            )
            return 1

    args.out.mkdir(parents=True, exist_ok=True)
    write_atomic(args.out / "intent_model.bin", payload)
    write_atomic(
        args.out / "intent_model.json",
        (json.dumps(exported.to_json(), ensure_ascii=False, indent=1) + "\n").encode("utf-8"),
    )
    write_atomic(
        args.out / "golden_vectors.json",
        (json.dumps(golden, ensure_ascii=False, indent=1) + "\n").encode("utf-8"),
    )
    write_atomic(
        args.out / "training_report.json",
        (json.dumps(report, ensure_ascii=False, indent=1) + "\n").encode("utf-8"),
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
