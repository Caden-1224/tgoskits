"""Reference implementation of the hashed character n-gram intent model.

The model is deliberately small and integer-only at inference time so the exact
same scores can be reproduced on ESP32-P4 (RV32IMAC, no FPU) without importing a
host training stack.  See README.md for the on-wire layout and the integer
inference contract.

Training uses floating point logistic regression; export quantizes the weights
to int8 and records the scale.  Only ``classify`` is part of the target-side
contract.
"""

from __future__ import annotations

from dataclasses import dataclass
import json
import math
import random
import struct
from pathlib import Path

MAGIC = b"ITM1"
VERSION = 1
FEATURES = 1024
MAX_N = 3
FNV_OFFSET_BASIS = 2166136261
FNV_PRIME = 16777619
CLASSES = ("wake", "preempt", "other")
UNKNOWN = "unknown"
OTHER = "other"
# Classes are order sensitive: index 2 is the explicit "not one of the two
# scheduling intents" class.  The unknown rule is: argmax == other, or the gap
# between the top two integer scores is below ``unknown_margin``.
OTHER_INDEX = 2
MODEL_LIMIT_BYTES = 16 * 1024
WORK_BUFFER_LIMIT_BYTES = 4 * 1024
if CLASSES[OTHER_INDEX] != OTHER:
    raise RuntimeError("OTHER_INDEX must point at the 'other' class")

# Characters removed before feature extraction.  Removing punctuation keeps
# character n-grams adjacent across clause boundaries (e.g. "醒？任务").
_PUNCTUATION = set(
    "，。？！、；：“”‘’（）()[]{}.,!?;:'\"`~@#$%^&*_-+=|\\/<>《》【】…—·"
)

# Explicit Unicode White_Space set.  This is deliberately not Python's
# str.isspace(), which also accepts U+001C..U+001F where Rust's
# char::is_whitespace() does not; target and host must agree bit-for-bit.
_WHITESPACE = frozenset(
    "\t\n\v\f\r \u0085\u00a0\u1680"
    + "".join(chr(c) for c in range(0x2000, 0x200B))
    + "\u2028\u2029\u202f\u205f\u3000"
)


def normalize_text(text: str) -> str:
    """Lowercase ASCII, drop punctuation, collapse whitespace runs, trim."""
    out = []
    pending_space = False
    for ch in text:
        if ch in _PUNCTUATION:
            continue
        if ch in _WHITESPACE:
            pending_space = True
            continue
        if pending_space and out:
            out.append(" ")
        pending_space = False
        out.append(ch.lower() if ch.isascii() else ch)
    # Only the synthetic ASCII space separator can appear at the edges; using
    # str.strip() would apply Python's isspace() and drop U+001C..U+001F here.
    return "".join(out).strip(" ")


def fnv1a32(data: bytes) -> int:
    h = FNV_OFFSET_BASIS
    for b in data:
        h ^= b
        h = (h * FNV_PRIME) & 0xFFFFFFFF
    return h


def feature_indices(text: str, features: int = FEATURES, max_n: int = MAX_N) -> list[int]:
    """Return the sorted, de-duplicated hashed n-gram indices for ``text``."""
    chars = list(normalize_text(text))
    buckets = set()
    for n in range(1, max_n + 1):
        for i in range(len(chars) - n + 1):
            window = chars[i : i + n]
            payload = bytes([n]) + "".join(window).encode("utf-8")
            buckets.add(fnv1a32(payload) % features)
    return sorted(buckets)


def load_jsonl(path: Path) -> list[dict]:
    rows = []
    with path.open(encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if line:
                rows.append(json.loads(line))
    return rows


def _softmax(logits: list[float]) -> list[float]:
    m = max(logits)
    exps = [math.exp(x - m) for x in logits]
    total = sum(exps)
    return [x / total for x in exps]


def _sparse_logits(weights: list[list[float]], biases: list[float], idx: list[int]) -> list[float]:
    logits = list(biases)
    for k in range(len(logits)):
        row = weights[k]
        total = 0.0
        for i in idx:
            total += row[i]
        logits[k] += total
    return logits


def train_float(
    rows: list[dict],
    *,
    epochs: int = 400,
    lr: float = 0.5,
    l2: float = 1e-4,
    seed: int = 20261205,
) -> tuple[list[list[float]], list[float]]:
    """Train multinomial logistic regression with deterministic sparse SGD."""
    import random

    classes = list(CLASSES)
    index = {name: k for k, name in enumerate(classes)}
    samples = [(feature_indices(r["text"]), index[r["intent"]]) for r in rows]
    weights = [[0.0] * FEATURES for _ in classes]
    biases = [0.0] * len(classes)
    rng = random.Random(seed)
    order = list(range(len(samples)))
    for epoch in range(epochs):
        rng.shuffle(order)
        rate = lr / (1.0 + epoch * 0.01)
        for s in order:
            idx, label = samples[s]
            probs = _softmax(_sparse_logits(weights, biases, idx))
            for k in range(len(classes)):
                grad = probs[k] - (1.0 if k == label else 0.0)
                biases[k] -= rate * grad
                row = weights[k]
                for i in idx:
                    row[i] -= rate * (grad + l2 * row[i])
    return weights, biases


def quantize(
    weights: list[list[float]],
    biases: list[float],
    *,
    unknown_margin: int = 0,
) -> "Model":
    peak = max([abs(w) for row in weights for w in row] + [abs(b) for b in biases])
    scale = 127.0 / peak if peak > 0 else 1.0
    q_weights = []
    for row in weights:
        q_weights.append([max(-127, min(127, round(w * scale))) for w in row])
    q_biases = [round(b * scale) for b in biases]
    return Model(
        features=len(weights[0]),
        classes=list(CLASSES),
        weights=q_weights,
        biases=q_biases,
        scale=scale,
        unknown_margin=unknown_margin,
    )


@dataclass
class Model:
    features: int
    classes: list[str]
    weights: list[list[int]]
    biases: list[int]
    scale: float
    unknown_margin: int = 0
    max_n: int = MAX_N
    version: int = VERSION

    def __post_init__(self) -> None:
        if list(self.classes) != list(CLASSES):
            raise ValueError(f"unexpected classes {self.classes}")
        if len(self.weights) != len(self.classes):
            raise ValueError("weight rows must match class count")
        if len(self.biases) != len(self.classes):
            raise ValueError("bias count must match class count")
        for row in self.weights:
            if len(row) != self.features:
                raise ValueError("weight row width must match feature count")
            if any(w < -128 or w > 127 for w in row):
                raise ValueError("weights must be int8")
        if not 0 < self.features <= 4096:
            raise ValueError(f"unexpected feature count {self.features}")
        if not 1 <= self.max_n <= 4:
            raise ValueError(f"unexpected max n-gram length {self.max_n}")

    def scores(self, text: str) -> list[int]:
        idx = feature_indices(text, self.features, self.max_n)
        out = list(self.biases)
        for k in range(len(self.classes)):
            row = self.weights[k]
            out[k] += sum(row[i] for i in idx)
        return out

    def classify(self, text: str) -> tuple[str, list[int], int]:
        """Return (intent-or-unknown, integer scores, top-two margin)."""
        scores = self.scores(text)
        ranked = sorted(range(len(scores)), key=lambda k: (-scores[k], k))
        top, second = ranked[0], ranked[1]
        margin = scores[top] - scores[second]
        if top == OTHER_INDEX or margin < self.unknown_margin:
            return UNKNOWN, scores, margin
        return self.classes[top], scores, margin

    def to_bytes(self) -> bytes:
        header = struct.pack(
            "<4sHHBBfi",
            MAGIC,
            self.version,
            self.features,
            len(self.classes),
            self.max_n,
            self.scale,
            self.unknown_margin,
        )
        body = b"".join(struct.pack("<i", b) for b in self.biases)
        for row in self.weights:
            body += bytes((w & 0xFF) for w in row)
        return header + body

    @classmethod
    def from_bytes(cls, data: bytes) -> "Model":
        if len(data) < 18:
            raise ValueError("truncated header")
        magic, version, features, classes, max_n, scale, unknown_margin = struct.unpack(
            "<4sHHBBfi", data[:18]
        )
        if magic != MAGIC:
            raise ValueError(f"bad magic {magic!r}")
        if version != VERSION:
            raise ValueError(f"unsupported version {version}")
        if classes != len(CLASSES):
            raise ValueError(f"unexpected class count {classes}")
        if not 0 < features <= 4096:
            raise ValueError(f"unexpected feature count {features}")
        if not 1 <= max_n <= 4:
            raise ValueError(f"unexpected max n-gram length {max_n}")
        expected_len = 18 + 4 * classes + classes * features
        if len(data) != expected_len:
            raise ValueError(f"expected {expected_len} bytes, got {len(data)}")
        offset = 18
        biases = list(struct.unpack(f"<{classes}i", data[offset : offset + 4 * classes]))
        offset += 4 * classes
        weights = []
        for _ in range(classes):
            row = list(struct.unpack(f"<{features}b", data[offset : offset + features]))
            offset += features
            weights.append(row)
        return cls(
            features=features,
            classes=list(CLASSES),
            weights=weights,
            biases=biases,
            scale=scale,
            unknown_margin=unknown_margin,
            max_n=max_n,
            version=version,
        )

    def to_json(self) -> dict:
        return {
            "version": self.version,
            "features": self.features,
            "max_n": self.max_n,
            "classes": self.classes,
            "scale": self.scale,
            "unknown_margin": self.unknown_margin,
            "biases": self.biases,
            "weights": self.weights,
        }

    @classmethod
    def from_json(cls, data: dict) -> "Model":
        return cls(
            features=data["features"],
            classes=list(data["classes"]),
            weights=data["weights"],
            biases=data["biases"],
            scale=data["scale"],
            unknown_margin=data["unknown_margin"],
            max_n=data["max_n"],
            version=data["version"],
        )


def evaluate(model: Model, rows: list[dict]) -> dict:
    """Score the integer pipeline against semantic labels."""
    per_intent = {}
    correct = 0
    for row in rows:
        want = row["intent"] if row["intent"] != OTHER else UNKNOWN
        got, _, _ = model.classify(row["text"])
        ok = got == want
        correct += ok
        bucket = per_intent.setdefault(row["intent"], {"total": 0, "correct": 0, "misses": []})
        bucket["total"] += 1
        bucket["correct"] += ok
        if not ok:
            bucket["misses"].append({"text": row["text"], "got": got})
    return {"total": len(rows), "correct": correct, "per_intent": per_intent}
