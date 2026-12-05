#!/usr/bin/env python3
"""Pack host golden vectors into the compact board parity file.

Run from the repository root after ``train.py``:

    python3 tools/text-intent-model/export_board.py

The board app embeds ``board_vectors.bin`` next to the model.  The file is
little-endian and deliberately trivial to parse from ``no_std`` Rust; no JSON
parser or build-time code generation dependency is needed on the target.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import struct
import tempfile

from intent_model import CLASSES, UNKNOWN, Model, fnv1a32

HERE = Path(__file__).resolve().parent
DEFAULT_MODEL_DIR = HERE.parent.parent / "apps/arceos/p4-model-demo/model"
MAGIC = b"BGV1"
VERSION = 1
# magic, version, features, max_n, classes, count, model FNV-1a, margin, scale bits
HEADER = struct.Struct("<4sHHBBHIiI")


def expected_code(intent: str) -> int:
    if intent == UNKNOWN:
        return len(CLASSES)
    return CLASSES.index(intent)


def pack(model_payload: bytes, golden: dict) -> bytes:
    model = Model.from_bytes(model_payload)
    if golden["model_sha256"] != hashlib.sha256(model_payload).hexdigest():
        raise ValueError("golden model SHA-256 does not match intent_model.bin")
    if golden["classes"] != model.classes:
        raise ValueError("golden classes do not match the model")
    for key in ("features", "max_n", "unknown_margin"):
        if golden[key] != getattr(model, key):
            raise ValueError(f"golden {key} does not match the model")
    vectors = golden["vectors"]
    if len(vectors) > 0xFFFF:
        raise ValueError("too many vectors")

    out = bytearray(
        HEADER.pack(
            MAGIC,
            VERSION,
            model.features,
            model.max_n,
            len(model.classes),
            len(vectors),
            fnv1a32(model_payload),
            model.unknown_margin,
            struct.unpack("<I", struct.pack("<f", model.scale))[0],
        )
    )
    for vector in vectors:
        text = vector["text"].encode("utf-8")
        if len(text) > 0xFFFF:
            raise ValueError("vector text too long")
        out += struct.pack("<H", len(text))
        out += text
        out += struct.pack("<B", expected_code(vector["expected"]))
        out += struct.pack(f"<{len(CLASSES)}i", *vector["scores"])
    return bytes(out)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model-dir", type=Path, default=DEFAULT_MODEL_DIR)
    args = parser.parse_args()

    model_payload = (args.model_dir / "intent_model.bin").read_bytes()
    golden = json.loads((args.model_dir / "golden_vectors.json").read_text(encoding="utf-8"))
    payload = pack(model_payload, golden)
    out = args.model_dir / "board_vectors.bin"
    with tempfile.NamedTemporaryFile(
        dir=out.parent, prefix=out.name + ".", suffix=".tmp", delete=False
    ) as tmp:
        tmp.write(payload)
        tmp_path = Path(tmp.name)
    try:
        os.replace(tmp_path, out)
    except BaseException:
        tmp_path.unlink(missing_ok=True)
        raise
    print(
        f"board_vectors.bin: {len(payload)} bytes, "
        f"{len(golden['vectors'])} vectors, model_fnv=0x{fnv1a32(model_payload):08x}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
