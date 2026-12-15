"""Tests for `tools/ci/check_images.py` — manifest validation and download
verification for the NexusAI OS image library (spec
2026-11-01-image-library-design.md). Host-only (HOST_ONLY_TESTS)."""
from __future__ import annotations

import copy
import hashlib
import importlib.util
import io
import json
import pathlib
import shutil
import tempfile
import unittest

REPO = pathlib.Path(__file__).resolve().parents[2]
_spec = importlib.util.spec_from_file_location("check_images", REPO / "tools" / "ci" / "check_images.py")
mod = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(mod)

GOOD = {
    "name": "my-image", "board": "orangepi-5b", "base_version": "v0.7.0", "tier": "unverified",
    "author": {"name": "A Person", "github": "aperson"},
    "description": "A test image", "changes": "Adds a script",
    "source_url": "https://example.com/src.tar.gz", "build_recipe_url": "https://example.com/recipe.md",
    "download_url": "https://example.com/img.img", "size": 1024, "sha256": "a" * 64,
    "signature_url": "https://example.com/img.sig", "license": "GPL-2.0-only", "created": "2026-11-01",
}
PATH = "images/orangepi-5b/my-image.json"


def disk_image(size: int = 4096, tail: bytes = b"") -> bytes:
    b = bytearray(size); b[446 + 4] = 0x0C; b[510] = 0x55; b[511] = 0xAA   # one MBR partition entry
    return bytes(b) + tail


def manifest_for(data: bytes) -> dict:
    m = copy.deepcopy(GOOD); m["size"] = len(data); m["sha256"] = hashlib.sha256(data).hexdigest(); return m


class ValidateTests(unittest.TestCase):
    def errs(self, **changes) -> list[str]:
        m = copy.deepcopy(GOOD)
        for k, v in changes.items():
            if v is None: m.pop(k, None)
            else: m[k] = v
        return mod.validate_manifest(m, PATH)

    def test_valid_manifest_passes(self) -> None:
        self.assertEqual(self.errs(), [])

    def test_each_required_field(self) -> None:
        for f in ("name", "board", "base_version", "tier", "author", "description", "changes", "source_url",
                  "build_recipe_url", "download_url", "size", "sha256", "signature_url", "license", "created"):
            self.assertTrue(any(f in e for e in self.errs(**{f: None})), f)

    def test_http_url_rejected(self) -> None:
        self.assertTrue(self.errs(download_url="http://example.com/x.img"))
        self.assertTrue(self.errs(source_url="ftp://example.com/x"))

    def test_missing_source_url_and_license_rejected(self) -> None:
        self.assertTrue(any("source_url" in e for e in self.errs(source_url=None)))
        self.assertTrue(any("license" in e for e in self.errs(license=None)))
        self.assertTrue(any("license" in e for e in self.errs(license="")))

    def test_bad_sha256_rejected(self) -> None:
        for bad in ("A" * 64, "a" * 63, "g" * 64):
            self.assertTrue(any("sha256" in e for e in self.errs(sha256=bad)), bad)

    def test_unknown_board_and_tier_rejected(self) -> None:
        self.assertTrue(any("board" in e for e in self.errs(board="pdp-11")))
        self.assertTrue(any("tier" in e for e in self.errs(tier="gold")))

    def test_featured_requires_verified_or_official(self) -> None:
        self.assertTrue(any("featured" in e for e in self.errs(featured=True)))
        self.assertEqual(self.errs(featured=True, tier="verified", download_url=mod.COMMUNITY_HOSTED + "orangepi-5b-my-image.img"), [])
        self.assertEqual(self.errs(featured=True, tier="official", download_url=mod.PROJECT_RELEASES + "v1/x.img",
                                   signature_url=mod.PROJECT_RELEASES + "v1/x.sig"), [])

    def test_github_handle_must_be_a_plain_handle(self) -> None:
        for bad in ('x"><script>', "has space", "-leadinghyphen", "a" * 40, "a/b"):
            m = copy.deepcopy(GOOD); m["author"]["github"] = bad
            self.assertTrue(any("github" in e for e in mod.validate_manifest(m, PATH)), bad)

    def test_official_must_be_hosted_by_the_project(self) -> None:
        self.assertTrue(any("official" in e for e in self.errs(tier="official")))
        self.assertTrue(any("official" in e for e in self.errs(
            tier="official", download_url=mod.PROJECT_RELEASES + "v1/x.img")))  # signature still elsewhere

    def test_verified_must_be_hosted_by_the_project(self) -> None:
        self.assertTrue(any("verified" in e for e in self.errs(tier="verified")))
        self.assertTrue(any("verified" in e for e in self.errs(
            tier="verified", download_url=mod.PROJECT_RELEASES + "v1/x.img")))  # not the community-images release

    def test_source_url_must_be_a_tar_gz_archive(self) -> None:
        self.assertTrue(any("source_url" in e for e in self.errs(source_url="https://github.com/a/b")))
        self.assertEqual(self.errs(source_url="https://example.com/s.tar.gz"), [])

    def test_hosting_checks_reject_tricky_urls(self) -> None:
        P = mod.PROJECT_RELEASES; C = mod.COMMUNITY_HOSTED
        tricky = (C + "../../../evil/repo/raw/orangepi-5b-my-image.img",      # dot-segments
                  C + "%2e%2e/%2e%2e/orangepi-5b-my-image.img",               # percent-encoded dots
                  C + "orangepi-5b-my-image.img?x=1", C + "orangepi-5b-my-image.img#f",
                  "https://github.com@evil.example/oeminaga/nexusai-os/releases/download/community-images/orangepi-5b-my-image.img",
                  "https://github.com:444/oeminaga/nexusai-os/releases/download/community-images/orangepi-5b-my-image.img",
                  C.replace("https://", "https://x:y@") + "orangepi-5b-my-image.img",
                  C + "sub\\..\\orangepi-5b-my-image.img")
        for url in tricky:
            self.assertFalse(mod.is_hosted({"download_url": url}), url)
            self.assertTrue(any("verified" in e for e in self.errs(tier="verified", download_url=url)), url)
            self.assertTrue(any("official" in e for e in self.errs(tier="official", download_url=url, signature_url=P + "v1/x.sig")), url)
        self.assertTrue(mod.is_hosted({"download_url": C + "orangepi-5b-my-image.img"}))

    def test_verified_requires_the_exact_hosted_filename(self) -> None:
        C = mod.COMMUNITY_HOSTED
        self.assertEqual(self.errs(tier="verified", download_url=C + "orangepi-5b-my-image.img"), [])
        self.assertTrue(any("verified" in e for e in self.errs(tier="verified", download_url=C + "other.img")))
        self.assertTrue(any("verified" in e for e in self.errs(tier="verified", download_url=C + "my-image.img")))

    def test_path_must_match_board_and_name(self) -> None:
        m = copy.deepcopy(GOOD)
        self.assertTrue(mod.validate_manifest(m, "images/raspberry-pi/my-image.json"))
        self.assertTrue(mod.validate_manifest(m, "images/orangepi-5b/other.json"))

    def test_bad_size_and_date(self) -> None:
        self.assertTrue(self.errs(size=0))
        self.assertTrue(self.errs(created="yesterday"))

    def test_empty_images_dir_passes(self) -> None:
        td = pathlib.Path(tempfile.mkdtemp()); self.addCleanup(lambda: shutil.rmtree(td, ignore_errors=True))
        self.assertEqual(mod.check(td), [])
        (td / "images" / "orangepi-5b").mkdir(parents=True)
        (td / "images" / "orangepi-5b" / "my-image.json").write_text(json.dumps(GOOD))
        self.assertEqual(mod.check(td), [])
        (td / "images" / "orangepi-5b" / "bad.json").write_text("{}")
        self.assertTrue(mod.check(td))

    def test_real_repo_passes(self) -> None:
        self.assertEqual(mod.check(REPO), [])


class VerifyTests(unittest.TestCase):
    def verify(self, data: bytes, manifest: dict | None = None, chunk: int = 1 << 20) -> list[str]:
        m = manifest or manifest_for(data)
        return mod.verify_download(m, open_stream=lambda url: io.BytesIO(data), chunk=chunk)

    def test_good_image_passes(self) -> None:
        self.assertEqual(self.verify(disk_image()), [])

    def test_wrong_checksum_fails(self) -> None:
        d = disk_image(); m = manifest_for(d); m["sha256"] = "b" * 64
        self.assertTrue(any("sha256" in e for e in self.verify(d, m)))

    def test_wrong_size_fails(self) -> None:
        d = disk_image(); m = manifest_for(d); m["size"] = len(d) + 1
        self.assertTrue(any("size" in e for e in self.verify(d, m)))

    def test_missing_boot_signature_fails(self) -> None:
        d = bytes(4096)
        self.assertTrue(any("boot signature" in e for e in self.verify(d)))

    def test_private_key_marker_fails(self) -> None:
        for marker in (b"-----BEGIN " + b"PRIVATE KEY-----", b"-----BEGIN EC " + b"PRIVATE KEY-----",
                       b"-----BEGIN RSA " + b"PRIVATE KEY-----", b"-----BEGIN OPENSSH " + b"PRIVATE KEY-----",
                       b"fs_key" + b"_seed"):
            self.assertTrue(any("secret" in e for e in self.verify(disk_image(tail=b"xx" + marker + b"yy"))), marker)

    def test_marker_split_across_chunks_fails(self) -> None:
        marker = b"-----BEGIN " + b"PRIVATE KEY-----"
        d = disk_image(size=1000, tail=b"." * 10 + marker + b"." * 10)
        self.assertTrue(any("secret" in e for e in self.verify(d, chunk=64)))
        self.assertEqual(self.verify(disk_image(size=1000, tail=b"." * 200), chunk=64), [])

    def test_more_pem_forms_fail(self) -> None:
        for marker in (b"-----BEGIN ENCRYPTED " + b"PRIVATE KEY-----", b"-----BEGIN DSA " + b"PRIVATE KEY-----"):
            self.assertTrue(any("secret" in e for e in self.verify(disk_image(tail=marker))), marker)

    def test_no_partition_table_fails(self) -> None:
        b = bytearray(4096); b[510] = 0x55; b[511] = 0xAA
        self.assertTrue(any("partition table" in e for e in self.verify(bytes(b))))

    def test_gpt_header_counts_as_a_partition_table(self) -> None:
        b = bytearray(4096); b[510] = 0x55; b[511] = 0xAA; b[512:520] = b"EFI PART"
        self.assertEqual(self.verify(bytes(b)), [])

    def test_oversized_stream_stops_early_and_fails(self) -> None:
        class Endless(io.RawIOBase):
            reads = 0
            def readable(self): return True
            def readinto(self, buf):
                Endless.reads += 1
                if Endless.reads > 50: raise AssertionError("kept reading an endless stream")
                buf[:] = b"\x00" * len(buf); return len(buf)
        m = manifest_for(disk_image());
        errs = mod.verify_download(m, open_stream=lambda url: io.BufferedReader(Endless(), 1024), chunk=1024)
        self.assertTrue(any("larger" in e for e in errs), errs)

    def test_source_and_recipe_urls_must_resolve(self) -> None:
        m = copy.deepcopy(GOOD)
        self.assertEqual(mod.check_urls_resolve(m, status_of=lambda u: 200), [])
        errs = mod.check_urls_resolve(m, status_of=lambda u: 404 if u == m["source_url"] else 200)
        self.assertTrue(any("source_url" in e for e in errs), errs)
        errs = mod.check_urls_resolve(m, status_of=lambda u: 0)
        self.assertEqual(len(errs), 2)


class CliTests(unittest.TestCase):
    def setUp(self) -> None:
        self.td = pathlib.Path(tempfile.mkdtemp()); self.addCleanup(lambda: shutil.rmtree(self.td, ignore_errors=True))

    def test_verify_local_accepts_good_and_rejects_tampered(self) -> None:
        data = disk_image(); img = self.td / "i.img"; img.write_bytes(data)
        man = self.td / "images" / "orangepi-5b" / "my-image.json"; man.parent.mkdir(parents=True)
        man.write_text(json.dumps(manifest_for(data)))
        self.assertEqual(mod.main(["--verify-local", str(man), str(img)]), 0)
        img.write_bytes(data + b"x")
        self.assertEqual(mod.main(["--verify-local", str(man), str(img)]), 1)

    def test_urls_command_checks_source_and_recipe_links(self) -> None:
        man = self.td / "images" / "orangepi-5b" / "my-image.json"; man.parent.mkdir(parents=True)
        man.write_text(json.dumps(manifest_for(disk_image())))
        orig = mod._head_status
        try:
            mod._head_status = lambda u: 200
            self.assertEqual(mod.main(["--urls", str(man)]), 0)
            mod._head_status = lambda u: 404
            self.assertEqual(mod.main(["--urls", str(man)]), 1)
        finally:
            mod._head_status = orig

    def test_verify_reports_bad_json_without_crashing(self) -> None:
        bad = self.td / "images" / "orangepi-5b" / "x.json"; bad.parent.mkdir(parents=True); bad.write_text("[1,2]")
        self.assertEqual(mod.main(["--verify", str(bad)]), 1)


if __name__ == "__main__":
    unittest.main()
