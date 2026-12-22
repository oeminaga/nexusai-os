"""Tests for `tools/site/gen_site.py` — the committed site must equal what the
generator produces, so pages can always be regenerated from the repo.
Host-only (HOST_ONLY_TESTS)."""
from __future__ import annotations

import pathlib
import re
import subprocess
import sys
import tempfile
import unittest

REPO = pathlib.Path(__file__).resolve().parents[2]
GEN = REPO / "tools" / "site" / "gen_site.py"
SITE = REPO / "docs" / "site"
# Source line counts move with every kernel commit: the pages workflow
# regenerates the site at deploy, so the committed ones may be older.
LINE_COUNT = re.compile(rb"(?:<strong>[\d,]+k</strong>|\b\d[\d,]*) lines of ")


class GeneratorTests(unittest.TestCase):
    def test_generator_reproduces_committed_site(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            r = subprocess.run([sys.executable, str(GEN), "--out", td], capture_output=True, text=True, cwd=REPO)
            self.assertEqual(r.returncode, 0, r.stderr)
            made = {p.name: p.read_bytes() for p in pathlib.Path(td).glob("*.html")}
            for name in ("images.json", "get_image.py"):
                self.assertEqual((pathlib.Path(td) / name).read_bytes(), (SITE / name).read_bytes(), name)
        # drivers.html comes from tools/driver_catalog.py (its own check:
        # `driver_catalog.py check`), not from gen_site.py.
        committed = {p.name: p.read_bytes() for p in SITE.glob("*.html") if p.name != "drivers.html"}
        self.assertEqual(sorted(made), sorted(committed))
        for name in committed:
            self.assertEqual(LINE_COUNT.sub(b"N lines of ", made[name]), LINE_COUNT.sub(b"N lines of ", committed[name]),
                             f"{name} differs from the generator output")

    def test_the_deploy_generates_the_pages_first(self) -> None:
        flow = (REPO / ".github" / "workflows" / "pages.yml").read_text()
        steps = [flow.index(s) for s in ("run: python3 tools/site/gen_site.py", "run: python3 tools/ci/check_site.py",
                                         "uses: actions/upload-pages-artifact")]
        self.assertEqual(steps, sorted(steps))


import json


PROJECT = "https://github.com/oeminaga/nexusai-os/releases/download/"


def _manifest(name, board="orangepi-5b", tier="unverified", featured=False, github="aperson", sha="a" * 64, hosted=True):
    base = (PROJECT + "v0.7.0/") if tier == "official" else (PROJECT + "community-images/")
    if not hosted: base = "https://example.com/"
    asset = name if tier == "official" else f"{board}-{name}"
    m = {"name": name, "board": board, "base_version": "v0.7.0", "tier": tier,
         "author": {"name": "A Person", "github": github}, "description": f"{name} description",
         "changes": "Adds a script", "source_url": f"{base}{name}-source.tar.gz",
         "build_recipe_url": "https://example.com/recipe.md", "download_url": f"{base}{asset}.img",
         "size": 1024, "sha256": sha, "signature_url": f"{base}{name}.sig",
         "license": "GPL-2.0-only", "created": "2026-11-01"}
    if featured: m["featured"] = True
    return m


class ImagesPageTests(unittest.TestCase):
    def build(self, manifests):
        td = pathlib.Path(tempfile.mkdtemp()); self.addCleanup(lambda: __import__("shutil").rmtree(td, ignore_errors=True))
        repo = td / "repo"; out = td / "out"
        for m in manifests:
            d = repo / "images" / m["board"]; d.mkdir(parents=True, exist_ok=True)
            (d / f"{m['name']}.json").write_text(json.dumps(m))
        repo.mkdir(exist_ok=True)
        r = subprocess.run([sys.executable, str(GEN), "--out", str(out), "--repo", str(repo)],
                           capture_output=True, text=True, cwd=REPO)
        self.assertEqual(r.returncode, 0, r.stderr)
        return out

    def test_images_page_lists_each_manifest(self) -> None:
        out = self.build([_manifest("alpha-image", sha="b" * 64), _manifest("beta-image", board="raspberry-pi", github="other")])
        page = (out / "images.html").read_text()
        for needle in ("alpha-image", "beta-image", "v0.7.0", "b" * 64, "github.com/aperson", "github.com/other",
                       PROJECT + "community-images/orangepi-5b-alpha-image.img", PROJECT + "community-images/alpha-image-source.tar.gz"):
            self.assertIn(needle, page, needle)

    def test_every_community_entry_shows_tier_and_notice(self) -> None:
        page = (self.build([_manifest("a-img"), _manifest("v-img", tier="verified")]) / "images.html").read_text()
        self.assertIn("Unverified community", page); self.assertIn("Verified community", page)
        self.assertIn("Community images are the responsibility of their authors.", page)
        self.assertIn("shasum -a 256", page)

    def test_empty_library_page_explains_how_to_submit(self) -> None:
        page = (self.build([]) / "images.html").read_text()
        self.assertIn("images/README.md", page)
        self.assertIn("No images have been published yet", page)

    def test_nav_has_images_on_every_page(self) -> None:
        out = self.build([])
        for f in out.glob("*.html"):
            self.assertIn('href="images.html"', f.read_text(), f.name)

    def test_featured_entries_are_marked_and_listed_first(self) -> None:
        page = (self.build([_manifest("zz-plain"), _manifest("aa-other"), _manifest("mm-star", tier="verified", featured=True)]) / "images.html").read_text()
        self.assertIn("Featured", page)
        self.assertLess(page.index("mm-star"), page.index("aa-other"))
        self.assertLess(page.index("mm-star"), page.index("zz-plain"))

    def test_official_listed_before_community_within_featured(self) -> None:
        page = (self.build([_manifest("aa-community", tier="verified", featured=True),
                            _manifest("zz-official", tier="official", featured=True)]) / "images.html").read_text()
        self.assertLess(page.index("zz-official"), page.index("aa-community"))

    def test_unsafe_manifests_are_not_rendered(self) -> None:
        bad_url = _manifest("evil-url"); bad_url["download_url"] = "javascript:alert(1)"
        bad_src = _manifest("evil-src"); bad_src["source_url"] = "data:text/html,<script>1</script>"
        bad_gh = _manifest("evil-gh", github='x"><script>alert(1)</script>')
        good = _manifest("good-one")
        page = (self.build([bad_url, bad_src, bad_gh, good]) / "images.html").read_text()
        self.assertIn("good-one", page)
        for needle in ("evil-url", "evil-src", "evil-gh", "javascript:", "<script>alert"):
            self.assertNotIn(needle, page, needle)

    def test_community_images_not_yet_hosted_are_not_listed(self) -> None:
        page = (self.build([_manifest("pending-img", hosted=False), _manifest("hosted-img")]) / "images.html").read_text()
        self.assertIn("hosted-img", page); self.assertNotIn("pending-img", page)

    def test_each_board_shows_its_maturity(self) -> None:
        page = (self.build([_manifest("a-img"), _manifest("p-img", board="raspberry-pi")]) / "images.html").read_text()
        self.assertIn("Boots on silicon", page)
        self.assertIn("Pending", page)

    def test_no_claim_that_tags_are_signed(self) -> None:
        page = (self.build([]) / "images.html").read_text()
        self.assertNotIn("signed tag", page)

    def test_get_started_links_boards_that_have_images(self) -> None:
        out = self.build([_manifest("alpha-image")])
        gs = (out / "get-started.html").read_text()
        self.assertIn('href="images.html#orangepi-5b"', gs)
        self.assertIn("Coming soon", gs)  # other boards still have none


if __name__ == "__main__":
    unittest.main()
