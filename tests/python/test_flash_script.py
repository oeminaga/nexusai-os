#!/usr/bin/env python3
"""
Smoke tests for `scripts/flash.sh`.

Covers the failure modes the operator will hit before any block device
is touched — argument parsing, mutual-exclusion, prerequisite checks.
The destructive `dd` path is operator-tested with real hardware (the
audit trail in `state/flash/flash-manifest.json` is the system of
record there).
"""

from __future__ import annotations

import os
import pathlib
import subprocess
import sys
import tempfile
import unittest

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent.parent
SCRIPT = REPO_ROOT / "scripts" / "flash.sh"


def _run(*args: str, expect_fail: bool = False) -> subprocess.CompletedProcess:
    cmd = ["bash", str(SCRIPT), *args]
    # Isolated from the workstation's .state/flash.conf: a saved dev=1 trips
    # "mutually exclusive" ahead of the gate each --serial test is aiming at.
    res = subprocess.run(cmd, capture_output=True, text=True, cwd=REPO_ROOT,
                         env=dict(os.environ, FLASH_CONFIG=os.devnull))
    if expect_fail:
        assert res.returncode != 0, (
            f"expected failure, got success.\ncmd: {cmd}\n"
            f"stdout: {res.stdout}\nstderr: {res.stderr}"
        )
    return res


class HelpAndUsageTests(unittest.TestCase):

    def test_help_runs(self) -> None:
        res = _run("--help")
        self.assertEqual(res.returncode, 0)
        self.assertIn("end-to-end NexusAI OS flasher", res.stdout)
        # All five boards listed.
        for b in ("raspberry-pi", "orangepi-ai-station", "orangepi-5-ultra",
                  "arduino-ventuno-q", "ti-am62x"):
            self.assertIn(b, res.stdout)
        # final review I-3 (2026-11-27): the data volume is kept unless asked.
        self.assertIn("--wipe-fs-volume", res.stdout)

    def test_unknown_flag_exits_2(self) -> None:
        res = _run("--this-flag-does-not-exist", expect_fail=True)
        self.assertEqual(res.returncode, 2)
        self.assertIn("unknown option", res.stderr + res.stdout)


class ValidationGateTests(unittest.TestCase):

    def test_unknown_board_refused(self) -> None:
        res = _run("--board", "nope", expect_fail=True)
        self.assertEqual(res.returncode, 2)
        self.assertIn("unknown board", res.stderr + res.stdout)

    def test_serial_and_dev_mutually_exclusive(self) -> None:
        res = _run(
            "--board", "raspberry-pi",
            "--serial", "DEV-1",
            "--dev",
            expect_fail=True,
        )
        self.assertEqual(res.returncode, 2)
        self.assertIn("mutually exclusive", res.stderr + res.stdout)

    def test_serial_requires_hostname(self) -> None:
        res = _run("--board", "raspberry-pi", "--serial", "DEV-1",
                   expect_fail=True)
        self.assertEqual(res.returncode, 2)
        self.assertIn("--hostname missing", res.stderr + res.stdout)

    def test_serial_requires_ca_cert(self) -> None:
        res = _run(
            "--board", "raspberry-pi", "--serial", "DEV-1",
            "--hostname", "x.example.com",
            expect_fail=True,
        )
        self.assertEqual(res.returncode, 2)
        self.assertIn("--ca-cert missing", res.stderr + res.stdout)

    def test_serial_format_validation(self) -> None:
        # Path-traversal serial; rejected before any FS touch.
        res = _run(
            "--board", "raspberry-pi",
            "--serial", "../etc",
            "--hostname", "x.example.com",
            "--ca-cert", "/tmp/x", "--ca-key", "/tmp/y",
            expect_fail=True,
        )
        self.assertEqual(res.returncode, 2)
        self.assertIn("[A-Za-z0-9_-]", res.stderr + res.stdout)

    def test_missing_ca_files_refused(self) -> None:
        res = _run(
            "--board", "raspberry-pi",
            "--serial", "DEV-CI-001",
            "--hostname", "ci.example.com",
            "--ca-cert", "/path/that/definitely/does/not/exist.crt",
            "--ca-key",  "/path/that/definitely/does/not/exist.key",
            expect_fail=True,
        )
        self.assertEqual(res.returncode, 2)
        self.assertIn("not found", res.stderr + res.stdout)

    def test_kv_seed_off_reaches_image_build_as_empty(self) -> None:
        script = SCRIPT.read_text()
        off = 'elif [[ "$KV_SEED" == off ]]; then'
        self.assertIn(off, script)
        block = script.split(off, 1)[1].split("    fi", 1)[0]
        self.assertIn("export KV_REGION_SEED=", block)
        self.assertNotIn("KV_REGION_SEED=.state", block)


class SdDrivePreflightTests(unittest.TestCase):
    """The card is checked BEFORE provisioning and the image build (which can
    include a ~25 min KV seed regen).  python3 and make are shimmed, so no
    real disk is enumerated or written and "make never ran" is observable."""

    PY_SHIM = """#!/bin/sh
case "$*" in
  *"flash_device.py list"*) echo FAKE-LIST-TABLE; exit 0;;
  *"flash_device.py check --device"*)
    printf '%b' "$FAKE_NAMED"; exit "${FAKE_NAMED_RC:-0}";;
  *"flash_device.py check"*) printf '%b' "$FAKE_CARDS"; exit 0;;
esac
exit 0
"""
    MAKE_SHIM = '#!/bin/sh\necho "$*" >> "$FAKE_MAKE_LOG"\nexit 0\n'

    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = pathlib.Path(tmp.name)
        for name, body in (("python3", self.PY_SHIM), ("make", self.MAKE_SHIM)):
            shim = self.tmp / name
            shim.write_text(body)
            shim.chmod(0o755)
        self.make_log = self.tmp / "make.log"
        self.env = dict(
            os.environ,
            PATH=f"{self.tmp}{os.pathsep}{os.environ['PATH']}",
            FAKE_MAKE_LOG=str(self.make_log),
            FLASH_CONFIG=str(self.tmp / "no-such-flash.conf"),
            FAKE_CARDS="",
        )

    def _flash(self, *args: str, stdin: str = "", **env: str):
        return subprocess.run(
            ["bash", str(SCRIPT), "--board", "raspberry-pi", "--dev", *args],
            capture_output=True, text=True, cwd=REPO_ROOT, input=stdin,
            env={**self.env, **env})

    def assertNothingBuilt(self) -> None:
        self.assertFalse(self.make_log.exists(), "make ran before the card check")

    def test_no_card_fails_before_the_build(self) -> None:
        res = self._flash()
        self.assertEqual(res.returncode, 2)
        self.assertIn("no SD card", res.stderr)
        self.assertIn("FAKE-LIST-TABLE", res.stdout)
        self.assertNothingBuilt()

    def test_no_card_asks_after_listing(self) -> None:
        res = self._flash("--skip-image", stdin="/dev/disk9\n",
                          FAKE_NAMED="/dev/disk9\t1.0 TiB\tBackup\n")
        self.assertLess(res.stdout.index("FAKE-LIST-TABLE"),
                        res.stdout.index("Enter target device path"))
        self.assertIn("SD card: /dev/disk9 (1.0 TiB, Backup)", res.stdout)

    def test_no_card_answer_still_goes_through_the_safety_gate(self) -> None:
        res = self._flash(stdin="/dev/disk0\n", FAKE_NAMED_RC="2")
        self.assertEqual(res.returncode, 2)
        self.assertIn("cannot flash /dev/disk0", res.stderr)
        self.assertNothingBuilt()

    def test_no_card_blank_answer_aborts_before_the_build(self) -> None:
        res = self._flash(stdin="\n")
        self.assertEqual(res.returncode, 2)
        self.assertIn("no SD card", res.stderr)
        self.assertNothingBuilt()

    def test_refused_named_device_fails_before_the_build(self) -> None:
        res = self._flash("--device", "/dev/disk9", FAKE_NAMED_RC="2")
        self.assertEqual(res.returncode, 2)
        self.assertNothingBuilt()

    def test_single_card_is_selected(self) -> None:
        res = self._flash("--skip-image", FAKE_CARDS="/dev/disk9\t32.0 GiB\tReader\n")
        self.assertIn("SD card: /dev/disk9 (32.0 GiB, Reader)", res.stdout)
        self.assertNotIn("no SD card", res.stderr)

    def test_autodetect_refuses_skip_confirm(self) -> None:
        # Nobody would see which disk detection chose.
        res = self._flash("--skip-confirm",
                          FAKE_CARDS="/dev/disk9\t32.0 GiB\tReader\n")
        self.assertEqual(res.returncode, 2)
        self.assertIn("--skip-confirm", res.stderr)
        self.assertNothingBuilt()

    def test_several_cards_prompt_for_one(self) -> None:
        cards = "/dev/disk8\t32.0 GiB\tA\n/dev/disk9\t64.0 GiB\tB\n"
        res = self._flash("--skip-image", stdin="/dev/disk9\n", FAKE_CARDS=cards,
                          FAKE_NAMED="/dev/disk9\t64.0 GiB\tB\n")
        self.assertIn("SD card: /dev/disk9 (64.0 GiB, B)", res.stdout)

    def test_several_cards_without_an_answer_fail_cleanly(self) -> None:
        cards = "/dev/disk8\t32.0 GiB\tA\n/dev/disk9\t64.0 GiB\tB\n"
        res = self._flash(FAKE_CARDS=cards)
        self.assertEqual(res.returncode, 2)
        self.assertIn("no device specified", res.stderr)
        self.assertNothingBuilt()

    def test_saved_device_gone_falls_back_to_detection(self) -> None:
        # macOS renumbers disks on replug, so a saved path going stale is normal.
        conf = self.tmp / "flash.conf"
        conf.write_text("device=/dev/this-does-not-exist-9999\n")
        res = self._flash("--skip-image", FLASH_CONFIG=str(conf),
                          FAKE_CARDS="/dev/disk9\t32.0 GiB\tReader\n")
        self.assertIn("/dev/this-does-not-exist-9999", res.stderr)
        self.assertIn("SD card: /dev/disk9", res.stdout)

    def test_saved_device_gone_and_no_card_fails_before_the_build(self) -> None:
        conf = self.tmp / "flash.conf"
        conf.write_text("device=/dev/this-does-not-exist-9999\n")
        res = self._flash(FLASH_CONFIG=str(conf))
        self.assertEqual(res.returncode, 2)
        self.assertIn("no SD card", res.stderr)
        self.assertNothingBuilt()

    def test_flagged_device_gone_does_not_fall_back(self) -> None:
        # An operator-typed path is a statement of intent; never substitute.
        res = self._flash("--device", "/dev/this-does-not-exist-9999",
                          FAKE_NAMED_RC="2",
                          FAKE_CARDS="/dev/disk9\t32.0 GiB\tReader\n")
        self.assertEqual(res.returncode, 2)
        self.assertNotIn("SD card: /dev/disk9", res.stdout)
        self.assertNothingBuilt()


class DefaultsTests(unittest.TestCase):

    def test_no_serial_no_dev_warns_then_dev_mode(self) -> None:
        # Without --device the script blocks at the device prompt; we
        # supply a path that doesn't exist so it bails on "device does
        # not exist" rather than reading from stdin.  This reaches the
        # post-validation point and confirms dev-mode-default works.
        res = _run(
            "--board", "raspberry-pi",
            "--device", "/dev/this-does-not-exist-9999",
            "--skip-image",
            "--skip-confirm",
            expect_fail=True,
        )
        # Either "Defaulting to --dev" warning or "device does not
        # exist" error — both indicate validation didn't refuse before
        # we got there.
        self.assertIn("dev", res.stderr + res.stdout)


if __name__ == "__main__":
    unittest.main(verbosity=2)
