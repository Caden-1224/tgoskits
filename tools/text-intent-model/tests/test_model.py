from __future__ import annotations

import hashlib
import json
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest

from export_board import HEADER, MAGIC, VERSION, pack
from intent_model import (
    CLASSES,
    FEATURES,
    _PUNCTUATION,
    _WHITESPACE,
    MODEL_LIMIT_BYTES,
    WORK_BUFFER_LIMIT_BYTES,
    Model,
    evaluate,
    feature_indices,
    fnv1a32,
    load_jsonl,
    normalize_text,
)

ROOT = Path(__file__).resolve().parents[3]
TOOL_DIR = ROOT / "tools/text-intent-model"
MODEL_DIR = ROOT / "apps/arceos/p4-model-demo/model"


class ContractTest(unittest.TestCase):
    def test_normalization(self) -> None:
        self.assertEqual(normalize_text("  Hi，  任务！\n"), "hi 任务")
        self.assertEqual(normalize_text("最晚迟了多久才醒？"), "最晚迟了多久才醒")
        # U+001C is not Unicode White_Space, so host and Rust both keep it.
        self.assertEqual(normalize_text("\u001c"), "\u001c")

    def test_documented_character_counts(self) -> None:
        self.assertEqual(len(_WHITESPACE), 25)
        self.assertEqual(sum(ch.isascii() for ch in _PUNCTUATION), 32)
        self.assertEqual(len(_PUNCTUATION) - 32, 20)

    def test_hash_is_pinned(self) -> None:
        self.assertEqual(fnv1a32(b"abc"), 0x1A47E90B)
        self.assertEqual(feature_indices("最晚迟了多久才醒")[:5], [6, 119, 130, 146, 193])
        self.assertEqual(len(feature_indices("最晚迟了多久才醒")), 21)
        self.assertEqual(feature_indices(""), [])

    def test_empty_input_scores_are_biases(self) -> None:
        model = Model.from_bytes((MODEL_DIR / "intent_model.bin").read_bytes())
        self.assertEqual(model.scores("，。！？ \t\n"), model.biases)

    def test_tie_and_margin_rule(self) -> None:
        model = Model(
            features=2,
            classes=list(CLASSES),
            weights=[[0, 0], [0, 0], [0, 0]],
            biases=[5, 5, 0],
            scale=1.0,
            unknown_margin=0,
        )
        self.assertEqual(model.classify("x")[0], "wake")
        model.unknown_margin = 100
        self.assertEqual(model.classify("x")[0], "unknown")

    def test_corrupt_payload_is_rejected_early(self) -> None:
        payload = (MODEL_DIR / "intent_model.bin").read_bytes()
        with self.assertRaises(ValueError):
            Model.from_bytes(payload[:-1])
        with self.assertRaises(ValueError):
            Model.from_bytes(b"BAD!" + payload[4:])
        with self.assertRaises(ValueError):
            Model(2, list(CLASSES), [[0, 0], [0, 0], [0, 128]], [0, 0, 0], 1.0)
        with self.assertRaises(ValueError):
            Model(3, list(CLASSES), [[0, 0], [0, 0], [0, 0]], [0, 0, 0], 1.0)


class ExportTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.payload = (MODEL_DIR / "intent_model.bin").read_bytes()
        cls.model = Model.from_bytes(cls.payload)
        cls.golden = json.loads((MODEL_DIR / "golden_vectors.json").read_text(encoding="utf-8"))
        cls.report = json.loads((MODEL_DIR / "training_report.json").read_text(encoding="utf-8"))

    def test_binary_roundtrip(self) -> None:
        self.assertEqual(self.model.to_bytes(), self.payload)

    def test_golden_header_matches_binary(self) -> None:
        self.assertEqual(self.golden["model_sha256"], hashlib.sha256(self.payload).hexdigest())
        for key in ("features", "max_n", "classes", "scale", "unknown_margin"):
            self.assertEqual(self.golden[key], getattr(self.model, key), key)

    def test_json_roundtrip(self) -> None:
        data = json.loads((MODEL_DIR / "intent_model.json").read_text(encoding="utf-8"))
        self.assertEqual(Model.from_json(data).to_bytes(), self.payload)

    def test_golden_vectors_match_integer_pipeline(self) -> None:
        self.assertTrue(self.golden["vectors"])
        for vector in self.golden["vectors"]:
            self.assertIn(vector["kind"], ("holdout", "semantic_edge", "parity"))
            intent, scores, _ = self.model.classify(vector["text"])
            self.assertEqual((intent, scores), (vector["expected"], vector["scores"]), vector["text"])

    def test_golden_set_covers_edges_and_does_not_shrink(self) -> None:
        vectors = {v["text"]: v for v in self.golden["vectors"]}
        self.assertEqual(len(vectors), self.report["golden_expected"])
        self.assertEqual(vectors["醒醒该起床了"]["expected"], "unknown")
        self.assertEqual(vectors["会议延迟了"]["expected"], "unknown")
        long_text = max(vectors, key=lambda text: len(text.encode("utf-8")))
        # Ticket 31 accepts `probe <sentence>` lines of at most 128 bytes.
        self.assertLessEqual(len(b"probe ") + len(long_text.encode("utf-8")), 128)

    def test_holdout_floors_and_unknown(self) -> None:
        holdout = load_jsonl(TOOL_DIR / "data/holdout.jsonl")
        result = evaluate(self.model, holdout)
        self.assertEqual(result, self.report["holdout_eval"])
        self.assertEqual(result["correct"], result["total"])
        for intent in ("wake", "preempt"):
            self.assertEqual(result["per_intent"][intent]["correct"], 20)
        # Unrelated input must never be answered as a scheduling metric.
        self.assertEqual(result["per_intent"]["other"]["correct"], 27)
        for extra in ("随便说点什么", "帮我数一下星星", "多久没睡了", ""):
            self.assertEqual(self.model.classify(extra)[0], "unknown", extra)
        known = [
            self.model.classify(v["text"])[2]
            for v in self.golden["vectors"]
            if v["kind"] != "parity" and v["expected"] != "unknown"
        ]
        self.assertEqual(min(known), self.report["min_known_margin"])
        self.assertGreaterEqual(min(known) - self.model.unknown_margin, 2)
        self.assertLess(max(self.report["calibration_margins"]), self.model.unknown_margin)

    def test_resource_budget(self) -> None:
        self.assertLessEqual(len(self.payload), MODEL_LIMIT_BYTES)
        self.assertEqual(self.model.features, FEATURES)
        self.assertLessEqual(self.report["work_buffer_upper_bytes"], WORK_BUFFER_LIMIT_BYTES)
        self.assertEqual(self.report["weights_bytes"], len(self.payload))
        self.assertEqual(hashlib.sha256(self.payload).hexdigest(), self.report["sha256"])
        self.assertEqual(len(self.report["sha256"]), 64)

    def test_board_vectors_match_host_golden(self) -> None:
        packed = pack(self.payload, self.golden)
        committed = (MODEL_DIR / "board_vectors.bin").read_bytes()
        self.assertEqual(packed, committed)
        fields = HEADER.unpack_from(committed)
        self.assertEqual(fields[0], MAGIC)
        self.assertEqual(fields[1], VERSION)
        self.assertEqual(fields[2], self.model.features)
        self.assertEqual(fields[3], self.model.max_n)
        self.assertEqual(fields[4], len(self.model.classes))
        self.assertEqual(fields[5], len(self.golden["vectors"]))
        self.assertEqual(fields[6], fnv1a32(self.payload))
        self.assertEqual(fields[7], self.model.unknown_margin)
        self.assertEqual(
            fields[8],
            int.from_bytes(struct.pack("<f", self.model.scale), "little"),
        )
        offset = HEADER.size
        for vector in self.golden["vectors"]:
            text_len = int.from_bytes(committed[offset : offset + 2], "little")
            offset += 2
            text = committed[offset : offset + text_len].decode("utf-8")
            offset += text_len
            self.assertEqual(text, vector["text"])
            expected = committed[offset]
            offset += 1
            scores = [
                int.from_bytes(
                    committed[offset + 4 * i : offset + 4 * i + 4], "little", signed=True
                )
                for i in range(len(CLASSES))
            ]
            offset += 4 * len(CLASSES)
            want = 3 if vector["expected"] == "unknown" else CLASSES.index(vector["expected"])
            self.assertEqual((expected, scores), (want, vector["scores"]), text)
        self.assertEqual(offset, len(committed))

    def test_export_is_deterministic(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            result = subprocess.run(
                [sys.executable, str(TOOL_DIR / "train.py"), "--out", tmp],
                cwd=ROOT,
                capture_output=True,
                text=True,
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            for name in ("intent_model.bin", "golden_vectors.json"):
                self.assertEqual(
                    (Path(tmp) / name).read_bytes(),
                    (MODEL_DIR / name).read_bytes(),
                    name,
                )


if __name__ == "__main__":
    unittest.main()
