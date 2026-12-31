#!/usr/bin/env python3
"""
Smoke tests for `tools/flash_device.py`.

The tool's destructive paths (dd to a block device) cannot be unit-
tested without real hardware, so these tests cover everything
non-destructive:

  * The safety gate refuses system disks, oversized devices, tiny
    devices, and devices with protected mount points.
  * Identity injection refuses bad serials, missing bundles, and
    bundles missing required files.  Accepts good bundles and
    produces deterministic SHA-256 output.
  * Argument validation: --confirm is mandatory; missing image / device
    paths fail cleanly; the `inject` subcommand validates the mount
    point.

Live-flash paths (`flash` with `--confirm`) are exercised by the
operator with a real SD card, on real hardware, with the audit log
verifying the result.
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent.parent
TOOL = REPO_ROOT / "tools" / "flash_device.py"

# Make the module importable for white-box tests.
sys.path.insert(0, str(REPO_ROOT / "tools"))
import flash_device  # type: ignore  # noqa: E402


def _run_cli(*args: str, expect_fail: bool = False) -> subprocess.CompletedProcess:
    cmd = [sys.executable, str(TOOL), *args]
    res = subprocess.run(cmd, capture_output=True, text=True)
    if expect_fail:
        assert res.returncode != 0, (
            f"expected failure, got success.\ncmd: {cmd}\n"
            f"stdout: {res.stdout}\nstderr: {res.stderr}"
        )
    return res


def _block_device(**overrides) -> flash_device.BlockDevice:
    defaults = dict(
        path="/dev/disk4",
        size_bytes=32 * 1024 * 1024 * 1024,
        model="Generic SD Card",
        is_system=False,
        mountpoints=[],
        removable=True,
        raw_metadata={"diskutil_info": {"RemovableMedia": True}},
    )
    defaults.update(overrides)
    return flash_device.BlockDevice(**defaults)


class SdCardDetectionTests(unittest.TestCase):
    """`make flash` auto-selects from these, so a false positive is a disk
    the operator did not mean to offer up."""

    def test_macos_external_ssd_is_not_a_card(self) -> None:
        # _list_devices_macos sets removable = "not internal", so this disk
        # has removable=True; only the raw media keys tell it apart.
        d = _block_device(raw_metadata={"diskutil_info": {
            "RemovableMedia": False, "Removable": False, "BusProtocol": "USB"}})
        self.assertFalse(flash_device.is_sd_like(d))

    def test_macos_usb_reader_is_a_card(self) -> None:
        d = _block_device(raw_metadata={"diskutil_info": {
            "RemovableMedia": True, "BusProtocol": "USB"}})
        self.assertTrue(flash_device.is_sd_like(d))

    def test_macos_builtin_reader_is_a_card(self) -> None:
        d = _block_device(raw_metadata={"diskutil_info": {
            "RemovableMedia": False, "BusProtocol": "Secure Digital"}})
        self.assertTrue(flash_device.is_sd_like(d))

    def test_linux_rm_flag_is_a_card(self) -> None:
        d = _block_device(path="/dev/sdb", raw_metadata={"rm": True})
        self.assertTrue(flash_device.is_sd_like(d))

    def test_linux_fixed_usb_disk_is_not_a_card(self) -> None:
        d = _block_device(path="/dev/sdb", removable=False,
                          raw_metadata={"rm": False})
        self.assertFalse(flash_device.is_sd_like(d))

    def test_linux_mmcblk_is_a_card_even_with_rm_clear(self) -> None:
        # Built-in SD hosts commonly report rm=0.
        d = _block_device(path="/dev/mmcblk0", removable=False,
                          raw_metadata={"rm": False})
        self.assertTrue(flash_device.is_sd_like(d))

    def test_usable_cards_skip_ones_the_safety_gate_refuses(self) -> None:
        good = _block_device(path="/dev/disk4")
        empty_reader = _block_device(path="/dev/disk5", size_bytes=0)
        system = _block_device(path="/dev/disk6", is_system=True)
        self.assertEqual(
            flash_device.usable_sd_cards([good, empty_reader, system],
                                         allow_large=False),
            [good])


class CheckCommandTests(unittest.TestCase):
    """`flash_device.py check` is what scripts/flash.sh runs before it builds."""

    def _check(self, devices, *args: str) -> tuple[int, str, str]:
        out, err = io.StringIO(), io.StringIO()
        with mock.patch.object(flash_device, "list_block_devices",
                               return_value=devices), \
                contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            rc = flash_device.main(["check", *args])
        return rc, out.getvalue(), err.getvalue()

    def test_no_device_prints_each_usable_card(self) -> None:
        rc, out, _ = self._check([_block_device(path="/dev/disk4", model="Reader")])
        self.assertEqual(rc, 0)
        self.assertEqual(out, "/dev/disk4\t32.0 GiB\tReader\n")

    def test_no_device_and_no_cards_prints_nothing(self) -> None:
        rc, out, _ = self._check([_block_device(is_system=True)])
        self.assertEqual(rc, 0)
        self.assertEqual(out, "")

    def test_named_device_absent_exits_2(self) -> None:
        rc, _, err = self._check([], "--device", "/dev/disk9")
        self.assertEqual(rc, 2)
        self.assertIn("/dev/disk9", err)
        self.assertIn("not found", err)

    def test_named_system_disk_exits_2(self) -> None:
        rc, _, err = self._check(
            [_block_device(path="/dev/disk0", is_system=True)],
            "--device", "/dev/disk0")
        self.assertEqual(rc, 2)
        self.assertIn("system disk", err)

    def test_named_empty_reader_says_no_media(self) -> None:
        rc, _, err = self._check([_block_device(size_bytes=0)],
                                 "--device", "/dev/disk4")
        self.assertEqual(rc, 2)
        self.assertIn("no media", err)

    def test_named_external_disk_passes_like_the_flash_path(self) -> None:
        # An explicit path gets the same verdict `flash` would give: the
        # card-like filter only governs what gets auto-selected.
        d = _block_device(raw_metadata={"diskutil_info": {"RemovableMedia": False}})
        rc, out, _ = self._check([d], "--device", "/dev/disk4")
        self.assertEqual(rc, 0)
        self.assertTrue(out.startswith("/dev/disk4\t"))

    def test_allow_large_reaches_the_safety_gate(self) -> None:
        big = _block_device(size_bytes=2 * 1024**4)
        self.assertEqual(self._check([big], "--device", "/dev/disk4")[0], 2)
        self.assertEqual(
            self._check([big], "--allow-large", "--device", "/dev/disk4")[0], 0)


class SafetyGateTests(unittest.TestCase):
    """The most important behaviour: refuse to flash system disks."""

    def _device(self, **overrides) -> flash_device.BlockDevice:
        defaults = dict(
            path="/dev/disk4",
            size_bytes=32 * 1024 * 1024 * 1024,  # 32 GiB SD card
            model="Generic SD Card",
            is_system=False,
            mountpoints=[],
            removable=True,
            raw_metadata={},
        )
        defaults.update(overrides)
        return flash_device.BlockDevice(**defaults)

    def test_refuses_system_disk(self) -> None:
        d = self._device(is_system=True, mountpoints=["/"])
        with self.assertRaises(flash_device.FlashRefused) as ctx:
            flash_device.safety_check(d, allow_large=False)
        self.assertIn("system disk", str(ctx.exception))

    def test_refuses_protected_mountpoint_even_when_not_marked_system(self) -> None:
        d = self._device(is_system=False, mountpoints=["/home"])
        with self.assertRaises(flash_device.FlashRefused):
            flash_device.safety_check(d, allow_large=False)

    def test_refuses_too_small(self) -> None:
        d = self._device(size_bytes=1 * 1024 * 1024)  # 1 MiB
        with self.assertRaises(flash_device.FlashRefused) as ctx:
            flash_device.safety_check(d, allow_large=False)
        self.assertIn("too small", str(ctx.exception))

    def test_refuses_too_large_without_override(self) -> None:
        d = self._device(size_bytes=2 * 1024**4)  # 2 TiB
        with self.assertRaises(flash_device.FlashRefused) as ctx:
            flash_device.safety_check(d, allow_large=False)
        self.assertIn("too large", str(ctx.exception))

    def test_accepts_too_large_with_override(self) -> None:
        d = self._device(size_bytes=2 * 1024**4)
        # Should NOT raise.
        flash_device.safety_check(d, allow_large=True)

    def test_accepts_typical_sd_card(self) -> None:
        d = self._device()  # 32 GiB, not system, no protected mounts
        flash_device.safety_check(d, allow_large=False)

    def test_refuses_each_protected_mountpoint(self) -> None:
        # Walk the full list — every entry must trigger refusal.
        for mp in flash_device.PROTECTED_MOUNTPOINTS:
            d = self._device(is_system=False, mountpoints=[mp])
            with self.assertRaises(
                flash_device.FlashRefused,
                msg=f"should refuse mount-point {mp}",
            ):
                flash_device.safety_check(d, allow_large=False)


class IdentityInjectionTests(unittest.TestCase):
    """Identity-bundle injection produces correct files, refuses bad
    inputs, and yields deterministic hashes."""

    def setUp(self) -> None:
        self.tmp = pathlib.Path(tempfile.mkdtemp(prefix="flash-test-"))
        self.bundle_root = self.tmp / "provisioning"
        self.bundle_root.mkdir()
        # Patch the module's expected provision-root.
        self._original_root = flash_device.DEFAULT_PROVISION_ROOT
        flash_device.DEFAULT_PROVISION_ROOT = self.bundle_root

    def tearDown(self) -> None:
        flash_device.DEFAULT_PROVISION_ROOT = self._original_root
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _make_bundle(self, serial: str, *, missing: list[str] | None = None) -> pathlib.Path:
        b = self.bundle_root / serial
        b.mkdir()
        files = {
            "tls_cert.pem":         b"-----BEGIN CERT-----\nfake\n-----END CERT-----\n",
            "tls_key.pem":          b"-----BEGIN KEY-----\nfake\n-----END KEY-----\n",
            "ca_cert.pem":          b"-----BEGIN CERT-----\nca\n-----END CERT-----\n",
            "ssh_host_ed25519":     b"OPENSSH PRIVATE KEY",
            "ssh_host_ed25519.pub": b"ssh-ed25519 AAAA...\n",
            "fs_key_seed.bin":      b"\x00" * 32,
            "manifest.json":        b'{"serial":"' + serial.encode() + b'"}',
        }
        for name, data in files.items():
            if missing and name in missing:
                continue
            (b / name).write_bytes(data)
        return b

    def test_inject_refuses_path_traversal_serial(self) -> None:
        with self.assertRaises(flash_device.FlashRefused):
            flash_device._bundle_dir("../etc")

    def test_inject_refuses_serial_with_slash(self) -> None:
        with self.assertRaises(flash_device.FlashRefused):
            flash_device._bundle_dir("a/b")

    def test_inject_refuses_missing_bundle(self) -> None:
        with self.assertRaises(flash_device.FlashRefused) as ctx:
            flash_device._bundle_dir("DEV-NOPE")
        self.assertIn("provisioning bundle", str(ctx.exception))

    def test_inject_refuses_bundle_missing_required_file(self) -> None:
        self._make_bundle("DEV-001", missing=["tls_cert.pem"])
        mount = self.tmp / "mount"
        mount.mkdir()
        with self.assertRaises(flash_device.FlashRefused) as ctx:
            flash_device.inject_identity("DEV-001", mount)
        self.assertIn("missing", str(ctx.exception).lower())

    def test_inject_writes_full_layout(self) -> None:
        self._make_bundle("DEV-002")
        mount = self.tmp / "mount"
        mount.mkdir()
        sha = flash_device.inject_identity("DEV-002", mount)
        self.assertEqual(len(sha), 64)
        layout = mount / "nexusai" / "identity"
        for name in (
            "tls_cert.pem", "tls_key.pem",
            "ssh_host_ed25519", "ssh_host_ed25519.pub",
            "fs_key_seed.bin", "manifest.json",
            "ca_cert.pem",
        ):
            self.assertTrue((layout / name).exists(), f"missing {name}")

    def test_inject_is_deterministic(self) -> None:
        self._make_bundle("DEV-003")
        mount_a = self.tmp / "mount-a"
        mount_b = self.tmp / "mount-b"
        mount_a.mkdir()
        mount_b.mkdir()
        sha_a = flash_device.inject_identity("DEV-003", mount_a)
        sha_b = flash_device.inject_identity("DEV-003", mount_b)
        self.assertEqual(sha_a, sha_b)


class CliInvocationTests(unittest.TestCase):
    """End-to-end argv handling — the failure modes operators see."""

    def test_help_runs(self) -> None:
        res = _run_cli("--help")
        self.assertIn("flash_device", res.stdout)
        self.assertIn("list", res.stdout)
        self.assertIn("flash", res.stdout)
        self.assertIn("inject", res.stdout)

    def test_list_runs(self) -> None:
        res = _run_cli("list")
        # Whatever's on the host, the table header must appear.
        self.assertIn("DEVICE", res.stdout)

    def test_list_json_is_valid(self) -> None:
        res = _run_cli("list", "--json")
        parsed = json.loads(res.stdout)
        self.assertIsInstance(parsed, list)

    def test_flash_without_image_path_fails(self) -> None:
        res = _run_cli("flash", "--device", "/dev/null", expect_fail=True)
        self.assertIn("--image", res.stderr.lower() + res.stdout.lower())

    def test_flash_without_device_fails(self) -> None:
        # Make a fake image so the image-path check passes.
        with tempfile.NamedTemporaryFile(suffix=".img") as f:
            f.write(b"\x00" * 1024)
            f.flush()
            res = _run_cli("flash", "--image", f.name, expect_fail=True)
            self.assertIn("--device", res.stderr.lower() + res.stdout.lower())

    def test_flash_to_nonexistent_image_fails(self) -> None:
        res = _run_cli(
            "flash",
            "--image", "/nonexistent/missing.img",
            "--device", "/dev/disk99",
            expect_fail=True,
        )
        self.assertIn("not found", res.stdout + res.stderr)

    def test_flash_to_nonexistent_device_fails(self) -> None:
        with tempfile.NamedTemporaryFile(suffix=".img") as f:
            f.write(b"\x00" * 1024)
            f.flush()
            res = _run_cli(
                "flash",
                "--image", f.name,
                "--device", "/dev/disk99999",
                expect_fail=True,
            )
            self.assertIn("not found", res.stdout + res.stderr)

    def test_inject_without_serial_fails(self) -> None:
        res = _run_cli(
            "inject",
            "--mount-point", "/tmp",
            expect_fail=True,
        )
        self.assertIn("--serial", res.stderr.lower() + res.stdout.lower())

    def test_inject_without_mount_point_fails(self) -> None:
        res = _run_cli(
            "inject",
            "--serial", "DEV-001",
            expect_fail=True,
        )
        self.assertIn("--mount-point", res.stderr.lower() + res.stdout.lower())


class HumanSizeTests(unittest.TestCase):
    """Cosmetic but operator-facing: size formatting must be readable."""

    def test_b(self):
        self.assertEqual(flash_device._human_size(0), "0.0 B")
        self.assertEqual(flash_device._human_size(512), "512.0 B")

    def test_kib(self):
        self.assertEqual(flash_device._human_size(2048), "2.0 KiB")

    def test_gib(self):
        self.assertEqual(flash_device._human_size(32 * 1024**3), "32.0 GiB")


class VerifyWriteTests(unittest.TestCase):
    """Readback verification should catch mismatches and support full-image mode."""

    def _device_for_file(self, path: pathlib.Path) -> flash_device.BlockDevice:
        return flash_device.BlockDevice(
            path=str(path),
            size_bytes=path.stat().st_size,
            model="test-device-file",
            is_system=False,
            mountpoints=[],
            removable=True,
            raw_metadata={},
        )

    def test_verify_write_matches_prefix(self) -> None:
        with tempfile.TemporaryDirectory(prefix="flash-verify-") as tmp_raw:
            tmp = pathlib.Path(tmp_raw)
            image = tmp / "image.img"
            device = tmp / "device.bin"
            image.write_bytes(b"abcdef0123456789")
            device.write_bytes(b"abcdef0123456789tail")

            ok, dev_hash = flash_device.verify_write(
                image,
                self._device_for_file(device),
                verify_bytes=16,
            )

            self.assertTrue(ok)
            self.assertEqual(dev_hash, flash_device._file_sha256(image, max_bytes=16))

    def test_verify_write_detects_mismatch(self) -> None:
        with tempfile.TemporaryDirectory(prefix="flash-verify-") as tmp_raw:
            tmp = pathlib.Path(tmp_raw)
            image = tmp / "image.img"
            device = tmp / "device.bin"
            image.write_bytes(b"abcdef0123456789")
            device.write_bytes(b"abcdefX123456789")

            ok, _ = flash_device.verify_write(
                image,
                self._device_for_file(device),
                verify_bytes=16,
            )

            self.assertFalse(ok)

    def test_requested_verify_all_uses_image_size(self) -> None:
        with tempfile.NamedTemporaryFile(suffix=".img") as f:
            f.write(b"x" * 123)
            f.flush()
            args = type("Args", (), {"verify_all": True, "verify_bytes": None, "no_verify": False})()
            self.assertEqual(
                flash_device._requested_verify_bytes(pathlib.Path(f.name), args),
                123,
            )

    def test_requested_verify_prefix_override(self) -> None:
        with tempfile.NamedTemporaryFile(suffix=".img") as f:
            f.write(b"x" * 123)
            f.flush()
            args = type("Args", (), {"verify_all": False, "verify_bytes": 32, "no_verify": False})()
            self.assertEqual(
                flash_device._requested_verify_bytes(pathlib.Path(f.name), args),
                32,
            )

    def test_requested_verify_disabled(self) -> None:
        with tempfile.NamedTemporaryFile(suffix=".img") as f:
            f.write(b"x" * 123)
            f.flush()
            args = type("Args", (), {"verify_all": False, "verify_bytes": None, "no_verify": True})()
            self.assertEqual(
                flash_device._requested_verify_bytes(pathlib.Path(f.name), args),
                0,
            )

    def test_raw_device_path_uses_rdisk_on_macos(self) -> None:
        original = flash_device._is_macos
        flash_device._is_macos = lambda: True
        try:
            self.assertEqual(flash_device._raw_device_path("/dev/disk29"), "/dev/rdisk29")
            self.assertEqual(flash_device._raw_device_path("/tmp/device.bin"), "/tmp/device.bin")
        finally:
            flash_device._is_macos = original


class ChecksumAndImagePrepTests(unittest.TestCase):
    def test_extract_sha256_from_common_line(self) -> None:
        line = "c7b6f640f03c8a563c4e1ce58f4658760006658ef5f0f6e8de1f8f21f8f4f0d9  image.img.xz"
        self.assertEqual(
            flash_device._extract_sha256(line),
            "c7b6f640f03c8a563c4e1ce58f4658760006658ef5f0f6e8de1f8f21f8f4f0d9",
        )

    def test_prepare_image_for_flash_decompresses_xz(self) -> None:
        with tempfile.TemporaryDirectory(prefix="flash-prep-") as tmp_raw:
            tmp = pathlib.Path(tmp_raw)
            source = tmp / "sample.img"
            source.write_bytes(b"nexusai-xz-test")
            compressed = tmp / "sample.img.xz"

            import lzma
            with lzma.open(compressed, "wb") as out:
                out.write(source.read_bytes())

            prepared, temp_dir = flash_device.prepare_image_for_flash(compressed)
            try:
                self.assertTrue(prepared.is_file())
                self.assertEqual(prepared.read_bytes(), b"nexusai-xz-test")
                self.assertIsNotNone(temp_dir)
            finally:
                if temp_dir is not None:
                    shutil.rmtree(temp_dir, ignore_errors=True)


class Efs2SuperblockWipeTests(unittest.TestCase):
    """degraded-review I-3 (2026-11-27): the EFS2 base comes from the image's
    KV-region marker (unseeded: last sector; seeded: region start), never a
    guessed LBA."""

    def _image(self, sectors: int, marker_lba: int) -> pathlib.Path:
        d = pathlib.Path(tempfile.mkdtemp())
        img = d / "card.img"
        with open(img, "wb") as fh:
            fh.truncate(sectors * 512)
            if marker_lba >= 0:
                fh.seek(marker_lba * 512)
                fh.write(flash_device.KV_MARKER + b"\x01\x00\x00\x00")
        self.addCleanup(shutil.rmtree, d)
        return img

    def test_base_from_unseeded_and_seeded_images(self):
        base_lba = 1000
        unseeded = self._image(base_lba + 1, base_lba)
        self.assertEqual(flash_device.efs2_base_from_image(unseeded), base_lba + flash_device.KV_REGION_SECTORS)
        seeded = self._image(base_lba + flash_device.KV_REGION_SECTORS, base_lba)
        self.assertEqual(flash_device.efs2_base_from_image(seeded), base_lba + flash_device.KV_REGION_SECTORS)
        plain = self._image(4096, -1)
        self.assertIsNone(flash_device.efs2_base_from_image(plain))


class FsVolumeKeptByDefaultTests(unittest.TestCase):
    """final review I-3 (2026-11-27): a full flash KEEPS the card's EFS2 data
    volume unless --wipe-fs-volume is given, and the wipe is confirmed (typed
    WIPE, or --yes) before anything is written."""

    def setUp(self) -> None:
        d = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, d)
        self.img = d / "card.img"
        self.base_lba = 1000
        with open(self.img, "wb") as fh:
            fh.truncate((self.base_lba + 1) * 512)
            fh.seek(self.base_lba * 512)
            fh.write(flash_device.KV_MARKER + b"\x01\x00\x00\x00")
        self.plain = d / "plain.img"
        with open(self.plain, "wb") as fh:
            fh.truncate(4096 * 512)
        self.dev = flash_device.BlockDevice(
            path="/dev/fake-card", size_bytes=64 * 1024 ** 3, model="fake",
            is_system=False, mountpoints=[], removable=True, raw_metadata={})
        self.log = d / "manifest.json"

    def _flash(self, image: pathlib.Path, *extra: str, tty_answer=None):
        args = flash_device.build_parser().parse_args(
            ["--log", str(self.log), "flash", "--image", str(image), "--device",
             self.dev.path, "--confirm", "--no-verify", "--skip-checksum", *extra])
        calls = {"write": 0, "wipe": 0}

        def fake_write(*_a, **_k):
            calls["write"] += 1
            return image.stat().st_size

        def fake_wipe(*_a, **_k):
            calls["wipe"] += 1
            return self.base_lba + flash_device.KV_REGION_SECTORS

        stdin = io.StringIO("" if tty_answer is None else tty_answer + "\n")
        stdin.isatty = lambda: tty_answer is not None  # type: ignore[attr-defined]
        out, err = io.StringIO(), io.StringIO()
        with mock.patch.object(flash_device, "list_block_devices", return_value=[self.dev]), \
                mock.patch.object(flash_device, "safety_check"), \
                mock.patch.object(flash_device, "validate_image_checksum", return_value=(True, None)), \
                mock.patch.object(flash_device, "unmount_target"), \
                mock.patch.object(flash_device, "write_image", side_effect=fake_write), \
                mock.patch.object(flash_device, "wipe_stale_fs_superblock", side_effect=fake_wipe), \
                mock.patch.object(flash_device, "append_flash_record"), \
                mock.patch.object(sys, "stdin", stdin), \
                contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            rc = args.func(args)
        return rc, calls, out.getvalue() + err.getvalue()

    def test_default_flash_keeps_the_volume_and_says_how_to_resolve_degraded(self) -> None:
        rc, calls, text = self._flash(self.img)
        self.assertEqual(rc, 0)
        self.assertEqual(calls, {"write": 1, "wipe": 0})
        self.assertIn("data volume kept", text)
        self.assertIn("format fs CONFIRM", text)
        self.assertIn("--wipe-fs-volume", text)

    def test_wipe_without_terminal_or_yes_is_refused_before_any_write(self) -> None:
        rc, calls, text = self._flash(self.img, "--wipe-fs-volume")
        self.assertEqual(rc, 2)
        self.assertEqual(calls, {"write": 0, "wipe": 0})
        self.assertIn("recordings", text)
        self.assertIn("nothing was written", text)

    def test_wipe_needs_the_typed_word(self) -> None:
        rc, calls, _ = self._flash(self.img, "--wipe-fs-volume", tty_answer="yes")
        self.assertEqual((rc, calls["write"]), (2, 0))
        rc, calls, text = self._flash(self.img, "--wipe-fs-volume", tty_answer="WIPE")
        self.assertEqual(rc, 0)
        self.assertEqual(calls, {"write": 1, "wipe": 1})
        self.assertNotIn("data volume kept", text)

    def test_yes_skips_the_prompt(self) -> None:
        rc, calls, _ = self._flash(self.img, "--wipe-fs-volume", "--yes")
        self.assertEqual(rc, 0)
        self.assertEqual(calls, {"write": 1, "wipe": 1})

    def test_wipe_on_an_image_without_the_marker_is_refused_before_any_write(self) -> None:
        rc, calls, text = self._flash(self.plain, "--wipe-fs-volume", "--yes")
        self.assertEqual(rc, 2)
        self.assertEqual(calls, {"write": 0, "wipe": 0})
        self.assertIn("never a guessed LBA", text)

    def test_old_keep_flag_is_gone(self) -> None:
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            flash_device.build_parser().parse_args(
                ["flash", "--image", "x", "--device", "y", "--keep-fs-volume"])


class LabCertRootTests(unittest.TestCase):
    """An image built with the lab example trust-bundle root gets no device
    identity (2026-12-31)."""

    def setUp(self) -> None:
        self.dir = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.dir, ignore_errors=True)

    def _image(self, name: str, data: bytes) -> pathlib.Path:
        path = self.dir / name
        path.write_bytes(data)
        return path

    def test_marker_found_also_across_a_read_boundary(self) -> None:
        marker = flash_device.CERT_LAB_ROOT_MARKER
        chunk = 4 * 1024 * 1024
        for offset in (0, 100, chunk - 5, chunk, 2 * chunk - len(marker) + 1):
            data = bytearray(2 * chunk + 64)
            data[offset:offset + len(marker)] = marker
            with self.subTest(offset=offset):
                self.assertTrue(flash_device.image_has_lab_cert_root(self._image("lab.img", bytes(data))))

    def test_plain_image_and_part_of_the_marker_are_not_lab(self) -> None:
        marker = flash_device.CERT_LAB_ROOT_MARKER
        self.assertFalse(flash_device.image_has_lab_cert_root(self._image("a.img", bytes(1024))))
        self.assertFalse(flash_device.image_has_lab_cert_root(self._image("b.img", marker[:-1] + b"x")))

    def test_refused_only_with_a_serial(self) -> None:
        lab = self._image("lab.img", b"\0" * 9 + flash_device.CERT_LAB_ROOT_MARKER)
        flash_device.refuse_lab_cert_root_with_serial(lab, None)
        flash_device.refuse_lab_cert_root_with_serial(self._image("ok.img", bytes(64)), "DEV-0001")
        with self.assertRaises(flash_device.FlashRefused) as refusal:
            flash_device.refuse_lab_cert_root_with_serial(lab, "DEV-0001")
        self.assertIn("CERT_EXAMPLE=0", str(refusal.exception))

    def test_build_and_tool_name_the_same_marker(self) -> None:
        build = (REPO_ROOT / "build.rs").read_text()
        self.assertIn('"%s"' % flash_device.CERT_LAB_ROOT_MARKER.decode(), build)


if __name__ == "__main__":
    unittest.main(verbosity=2)
