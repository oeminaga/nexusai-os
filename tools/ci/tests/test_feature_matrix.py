"""Tests for the CI feature matrix (C-FEATUREMATRIX, CI gap plan Task 6)."""
import os
import sys
import tomllib
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

import run_feature_matrix as rfm  # noqa: E402

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))


class FeatureMatrixTests(unittest.TestCase):
    def setUp(self):
        self.entries = rfm.load_entries(rfm.MATRIX_PATH)
        with open(os.path.join(ROOT, "Cargo.toml"), "rb") as fh:
            self.features = tomllib.load(fh)["features"]

    def test_every_board_bundle_and_product_bundle_is_compiled(self):
        covered = set().union(*(rfm.entry_features(e) for e in self.entries))
        required = {f for f in self.features if f.startswith("board-")}
        required |= {"medical-device", "agentic-os", "qemu-hvf", "qemu-hvf-smp"}
        self.assertEqual(sorted(required - covered), [])

    def test_no_danger_flags(self):
        for e in self.entries:
            self.assertEqual(rfm.entry_features(e) & rfm.DANGER, set(), e["id"])

    def test_ids_unique_and_modes_valid(self):
        ids = [e["id"] for e in self.entries]
        self.assertEqual(len(ids), len(set(ids)))
        for e in self.entries:
            self.assertIn(e["mode"], ("check", "build"))

    def test_shipped_5b_llm_image_is_a_release_build(self):
        e = next(e for e in self.entries if e["id"] == "orangepi-5b-llm-image")
        self.assertEqual(
            rfm.cargo_argv(e),
            ["cargo", "build", "--locked", "--target", "aarch64-unknown-none", "--release", "--features",
             "board-orangepi-5b,mali-csf,board-local-llm,llm-runtime,agent-control,llm-trace"],
        )


if __name__ == "__main__":
    unittest.main()
