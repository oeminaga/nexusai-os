"""Tests for `tools/ci/check_site.py` — the claims/links gate for docs/site
(spec 2026-10-31-github-pages-open-source-design.md, anti-goals + WP4).

Host-only (HOST_ONLY_TESTS in tests/python/run_python_tests.sh).
"""
from __future__ import annotations

import importlib.util
import pathlib
import shutil
import tempfile
import unittest

REPO = pathlib.Path(__file__).resolve().parents[2]
_spec = importlib.util.spec_from_file_location("check_site", REPO / "tools" / "ci" / "check_site.py")
mod = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(mod)

FOOTER = "<footer>© Okyaz Eminaga · GPL-2.0-only</footer>"
MEDICAL_LIMITS = " ".join(mod.MEDICAL_REQUIRED)


def page(body: str = "<p>hello</p>", head_extra: str = "", footer: str = FOOTER, viewport: bool = True) -> str:
    vp = '<meta name="viewport" content="width=device-width, initial-scale=1">' if viewport else ""
    return f"<!doctype html><html><head><meta charset=utf-8><title>t</title>{vp}{head_extra}</head><body>{body}{footer}</body></html>"


class SiteCheckTests(unittest.TestCase):
    def setUp(self) -> None:
        self.td = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(lambda: shutil.rmtree(self.td, ignore_errors=True))
        self.site = self.td / "docs" / "site"
        self.site.mkdir(parents=True)
        (self.td / "SECURITY.md").write_text("x")

    def run_check(self, **pages: str) -> list[str]:
        for name, html in pages.items():
            (self.site / f"{name}.html").write_text(html, encoding="utf-8")
        return mod.check(self.site, self.td)

    def test_clean_site_passes(self) -> None:
        self.assertEqual(self.run_check(index=page(), medical=page(MEDICAL_LIMITS)), [])

    def test_not_production_ready_passes(self) -> None:
        body = "<p>NexusAI OS is not production-ready and is documented, not certified.</p>"
        self.assertEqual(self.run_check(index=page(body), medical=page(MEDICAL_LIMITS)), [])

    def test_production_ready_fails(self) -> None:
        errs = self.run_check(index=page("<p>A production-ready OS.</p>"), medical=page(MEDICAL_LIMITS))
        self.assertTrue(any("production" in e for e in errs), errs)

    def test_compliance_claims_fail(self) -> None:
        for claim in ("HIPAA compliant", "FDA approved", "clinically validated", "certified for hospitals"):
            errs = self.run_check(index=page(f"<p>It is {claim}.</p>"), medical=page(MEDICAL_LIMITS))
            self.assertTrue(errs, claim)

    def test_medical_page_requires_protocol_limits(self) -> None:
        errs = self.run_check(index=page(), medical=page("<p>FHIR and DICOM.</p>"))
        self.assertTrue(any("medical.html" in e for e in errs), errs)

    def test_footer_requires_owner_and_license(self) -> None:
        errs = self.run_check(index=page(footer="<footer>hi</footer>"), medical=page(MEDICAL_LIMITS))
        self.assertTrue(any("footer" in e for e in errs), errs)

    def test_external_script_fails(self) -> None:
        head = '<script src="https://cdn.example.com/x.js"></script>'
        errs = self.run_check(index=page(head_extra=head), medical=page(MEDICAL_LIMITS))
        self.assertTrue(any("external" in e for e in errs), errs)

    def test_external_css_url_fails(self) -> None:
        (self.site / "site.css").write_text("@font-face{src:url(https://fonts.example.com/f.woff2)}")
        errs = self.run_check(index=page(), medical=page(MEDICAL_LIMITS))
        self.assertTrue(any("site.css" in e for e in errs), errs)

    def test_repo_link_must_exist(self) -> None:
        ok = f'<a href="{mod.REPO_BASE}SECURITY.md">s</a>'
        bad = f'<a href="{mod.REPO_BASE}NOPE.md">n</a>'
        self.assertEqual(self.run_check(index=page(ok), medical=page(MEDICAL_LIMITS)), [])
        errs = self.run_check(index=page(bad), medical=page(MEDICAL_LIMITS))
        self.assertTrue(any("NOPE.md" in e for e in errs), errs)

    def test_repo_folder_link_uses_tree(self) -> None:
        (self.td / "src").mkdir()
        ok = f'<a href="{mod.REPO_TREE}src">s</a> <a href="{mod.REPO_BASE}SECURITY.md">f</a>'
        self.assertEqual(self.run_check(index=page(ok), medical=page(MEDICAL_LIMITS)), [])
        for bad in (f'<a href="{mod.REPO_BASE}src">s</a>', f'<a href="{mod.REPO_TREE}SECURITY.md">f</a>'):
            errs = self.run_check(index=page(bad), medical=page(MEDICAL_LIMITS))
            self.assertTrue(any("wrong form" in e for e in errs), errs)

    def test_relative_link_must_exist(self) -> None:
        errs = self.run_check(index=page('<a href="missing.html">m</a>'), medical=page(MEDICAL_LIMITS))
        self.assertTrue(any("missing.html" in e for e in errs), errs)
        self.assertEqual(self.run_check(index=page('<a href="medical.html#x">m</a>'), medical=page(MEDICAL_LIMITS)), [])

    def test_viewport_required(self) -> None:
        errs = self.run_check(index=page(viewport=False), medical=page(MEDICAL_LIMITS))
        self.assertTrue(any("viewport" in e for e in errs), errs)

    # --- final-review fixes (2026-10-31) -------------------------------------
    def _fails(self, body: str, **kw) -> bool:
        return bool(self.run_check(index=page(body, **kw), medical=page(MEDICAL_LIMITS)))

    def test_negation_must_be_immediate(self) -> None:
        for bad in (
            "<p>It is not only certified but fast.</p>",
            "<p>With no cloud dependency, it is HIPAA compliant.</p>",
            "<p>Without setup it is production-ready.</p>",
            "<p>Not a bug: production-ready.</p>",
        ):
            self.assertTrue(self._fails(bad), bad)
        for good in (
            "<p>It has not been certified.</p>",
            "<p>It is not yet production-ready.</p>",
            "<p>Documented, not certified.</p>",
        ):
            self.assertFalse(self._fails(good), good)

    def test_block_boundaries_split_sentences(self) -> None:
        self.assertTrue(self._fails("<h2>Not yet</h2><p>Production-ready for clinics</p>"))
        self.assertTrue(self._fails("<ul><li>No telemetry</li><li>Certified for hospitals</li></ul>"))

    def test_tag_split_and_unicode_hyphen(self) -> None:
        self.assertTrue(self._fails("<p>production-<em>ready</em></p>"))
        self.assertTrue(self._fails("<p>production\u2011ready</p>"))

    def test_more_claim_forms(self) -> None:
        for claim in ("FDA compliant", "FDA-compliant", "HIPAA compliance", "compliant with HIPAA",
                      "cleared by the FDA", "510(k)-cleared", "FDA ready"):
            self.assertTrue(self._fails(f"<p>It is {claim}.</p>"), claim)

    def test_attributes_are_scanned(self) -> None:
        self.assertTrue(self._fails("<p>x</p>", head_extra='<meta name="description" content="Production-ready OS">'))
        self.assertTrue(self._fails('<p><img src="a.png" alt="HIPAA compliant badge"></p>'))
        self.assertTrue(self._fails('<p><a href="#" aria-label="certified for hospitals">x</a></p>'))

    def test_subdirectory_pages_are_checked(self) -> None:
        (self.site / "sub").mkdir()
        (self.site / "sub" / "x.html").write_text(page("<p>production-ready</p>"), encoding="utf-8")
        errs = self.run_check(index=page(), medical=page(MEDICAL_LIMITS))
        self.assertTrue(any("sub/x.html" in e for e in errs), errs)

    def test_relative_link_cannot_escape_site(self) -> None:
        errs = self.run_check(index=page('<a href="../../SECURITY.md">s</a>'), medical=page(MEDICAL_LIMITS))
        self.assertTrue(any("escapes" in e for e in errs), errs)

    def test_leaked_template_code_fails(self) -> None:
        for leak in ('See " + L("docs/x.md", "x") + ".', "{row(a, b)}", "{tag('5b')}"):
            self.assertTrue(self._fails(f"<p>{leak}</p>"), leak)

    def test_missing_media_file_fails(self) -> None:
        body = '<video poster="media/p.jpg"><source src="media/v.mp4" type="video/mp4"></video>'
        errs = self.run_check(index=page(body), medical=page(MEDICAL_LIMITS))
        self.assertTrue(any("media/v.mp4" in e for e in errs), errs)
        (self.site / "media").mkdir()
        (self.site / "media" / "v.mp4").write_bytes(b"x"); (self.site / "media" / "p.jpg").write_bytes(b"x")
        self.assertEqual(self.run_check(index=page(body), medical=page(MEDICAL_LIMITS)), [])

    def test_real_site_passes(self) -> None:
        site = REPO / "docs" / "site"
        if site.is_dir():
            self.assertEqual(mod.check(site, REPO), [])


if __name__ == "__main__":
    unittest.main()
