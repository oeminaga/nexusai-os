"""Tests for tools/images/{make_manifest,rewrite_manifest}.py (image library,
spec 2026-11-01-image-library-design.md). Host-only (HOST_ONLY_TESTS)."""
from __future__ import annotations

import hashlib
import importlib.util
import json
import pathlib
import shutil
import tempfile
import unittest

REPO = pathlib.Path(__file__).resolve().parents[2]


def load(rel: str, name: str):
    spec = importlib.util.spec_from_file_location(name, REPO / rel)
    m = importlib.util.module_from_spec(spec); spec.loader.exec_module(m); return m


check = load("tools/ci/check_images.py", "check_images")
mk = load("tools/images/make_manifest.py", "make_manifest")
rw = load("tools/images/rewrite_manifest.py", "rewrite_manifest")

REPO_URL = "https://github.com/oeminaga/nexusai-os"


class MakeManifestTests(unittest.TestCase):
    def setUp(self) -> None:
        self.td = pathlib.Path(tempfile.mkdtemp()); self.addCleanup(lambda: shutil.rmtree(self.td, ignore_errors=True))

    def test_official_manifest_is_valid_and_correct(self) -> None:
        img = self.td / "nexusai-orangepi-5b-v0.7.0.img"; data = b"\x00" * 510 + b"\x55\xaa" + b"x" * 100
        img.write_bytes(data)
        m = mk.make_manifest("orangepi-5b", "v0.7.0", img, REPO_URL, "v0.7.0", created="2026-11-01")
        self.assertEqual(m["tier"], "official")
        self.assertEqual(m["size"], len(data)); self.assertEqual(m["sha256"], hashlib.sha256(data).hexdigest())
        self.assertTrue(m["download_url"].startswith(f"{REPO_URL}/releases/download/v0.7.0/"))
        self.assertTrue(m["download_url"].endswith(img.name))
        self.assertEqual(check.validate_manifest(m, f"images/orangepi-5b/{m['name']}.json"), [])

    def test_name_is_a_valid_slug(self) -> None:
        img = self.td / "x.img"; img.write_bytes(b"y" * 600)
        m = mk.make_manifest("orangepi-5b", "v0.7.0-rc.1", img, REPO_URL, "v0.7.0-rc.1", created="2026-11-01")
        self.assertRegex(m["name"], r"^[a-z0-9][a-z0-9-]{1,48}$")


class RewriteManifestTests(unittest.TestCase):
    def test_only_the_two_urls_change_and_result_is_valid(self) -> None:
        td = pathlib.Path(tempfile.mkdtemp()); self.addCleanup(lambda: shutil.rmtree(td, ignore_errors=True))
        m = {"name": "my-image", "board": "orangepi-5b", "base_version": "v0.7.0", "tier": "unverified",
             "author": {"name": "A Person", "github": "aperson"}, "description": "d", "changes": "c",
             "source_url": "https://example.com/src.tar.gz", "build_recipe_url": "https://example.com/r.md",
             "download_url": "https://example.com/i.img", "size": 1024, "sha256": "a" * 64,
             "signature_url": "https://example.com/i.sig", "license": "GPL-2.0-only", "created": "2026-11-01"}
        f = td / "images" / "orangepi-5b" / "my-image.json"; f.parent.mkdir(parents=True)
        f.write_text(json.dumps(m))
        rw.rewrite_manifest(f, "https://github.com/oeminaga/nexusai-os/releases/download/community-images/my-image.img",
                            "https://github.com/oeminaga/nexusai-os/releases/download/community-images/my-image-source.tar.gz")
        out = json.loads(f.read_text())
        self.assertTrue(out["download_url"].endswith("/my-image.img"))
        self.assertTrue(out["source_url"].endswith("/my-image-source.tar.gz"))
        for k in m:
            if k not in ("download_url", "source_url"):
                self.assertEqual(out[k], m[k], k)
        self.assertEqual(check.validate_manifest(out, "images/orangepi-5b/my-image.json"), [])


if __name__ == "__main__":
    unittest.main()
