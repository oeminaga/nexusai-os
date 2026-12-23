#!/usr/bin/env python3
"""Console strings must not overclaim the medical listener surface
(documentation-dx-14, APPX medical-protocols-compliance-v05; TRUTH 2026-09-29).

Grep-style regression in the pattern of tests/python/test_pip_support.py:
cli.rs is not host-mountable, so the literals are checked as text.
"""
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CLI = (ROOT / "src/kernel/cli.rs").read_text(errors="replace")
TOPIC = (ROOT / "docs/ondevice_handbook/medical.md").read_text()
# 2026-12-23: `medical send` moves patient data out, so its limits must stay said.
SEND_GUIDE = (ROOT / "docs/development/medical-send.md").read_text()
CARGO = (ROOT / "Cargo.toml").read_text()

OVERCLAIMS = (
    "POST Observations to /fhir/Observation",
    "Sends ORU^R01 messages over TCP MLLP framing",
    "C-ECHO, C-STORE, C-FIND supported",
    "— GraphQL mutations\"",
    "DICOM DIMSE PDU (C-ECHO, C-STORE, C-FIND)",
    "sample Observation -> POST",
    "\"  DIMSE: C-ECHO, C-STORE, C-FIND\"",
    "C-FIND/C-MOVE",
    "C-GET/C-MOVE",
)
REQUIRED = (
    # C-FIND, the worklist and C-GET are served since 2026-12-12/-13/-23.
    "SCP listener: C-ECHO, C-STORE, Study Root C-FIND/C-GET, worklist",
    "mutations not implemented",
    # `medical send` sends results over HL7 and FHIR since 2026-12-23, a clinician only.
    "(not sent: this verb only prints)",
    "prints an ORU^R01 frame (not sent)",
    "Only a clinician sends results, with 'medical send'",
    "'medical fhir observe' prints a sample (not sent)",
)


class MedicalCliTruth(unittest.TestCase):
    def test_overclaims_absent(self):
        for s in OVERCLAIMS:
            self.assertNotIn(s, CLI, s)

    def test_truthful_wording_present(self):
        for s in REQUIRED:
            self.assertIn(s, CLI, s)

    def test_topic_splits_codec_from_listener(self):
        self.assertNotIn("DIMSE PDU support: C-ECHO (verification), C-STORE, C-FIND.", TOPIC)
        # What the DICOM listener does not do, and which switch opens what.
        self.assertIn("no C-MOVE", TOPIC)
        self.assertIn("`medstream enable`: C-GET `dicom-get`, worklist `fhir`", TOPIC)
        self.assertIn("receives and ACKs only", TOPIC)

    def test_send_is_described_as_experimental(self):
        topic = " ".join(TOPIC.split())
        guide = " ".join(SEND_GUIDE.split())
        self.assertIn("Experimental, off by default, only in builds with `medical-send`", topic)
        self.assertIn(
            "No real EHR, no real IEEE 11073 device and no device board has been used",
            guide,
        )
        self.assertIn("table of medical codes has not been reviewed", guide)
        for s in ("certified", "conformant"):
            self.assertNotIn(s, guide.lower(), s)

    def test_send_is_in_no_bundle(self):
        # The guide says no ready-made image has it.
        for line in CARGO.splitlines():
            if line.startswith(("medical-device =", "default =", "board-")):
                self.assertNotIn("medical-send", line)


if __name__ == "__main__":
    unittest.main()
