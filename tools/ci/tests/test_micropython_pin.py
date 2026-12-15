"""Tests for the MicroPython source pin (CI gap plan Task 3)."""
import hashlib
import os
import re
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
PIN = os.path.join(ROOT, "tools", "third_party", "micropython.pin")


def load_pin():
    values = {}
    with open(PIN, encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if line and not line.startswith("#"):
                key, _, value = line.partition("=")
                values[key] = value
    return values


class MicroPythonPinTests(unittest.TestCase):
    def test_pin_fields_are_well_formed(self):
        pin = load_pin()
        for key in ("MP_BASE_COMMIT", "MP_EXPECTED_TREE"):
            self.assertRegex(pin[key], r"^[0-9a-f]{40}$", key)
        self.assertRegex(pin["MP_PATCH_SHA256"], r"^[0-9a-f]{64}$")
        self.assertEqual(pin["MP_URL"], "https://github.com/micropython/micropython.git")

    def test_patch_matches_pinned_digest(self):
        pin = load_pin()
        with open(os.path.join(ROOT, pin["MP_PATCH"]), "rb") as fh:
            self.assertEqual(hashlib.sha256(fh.read()).hexdigest(), pin["MP_PATCH_SHA256"])

    def test_port_makefile_cross_compiler_is_overridable(self):
        with open(os.path.join(ROOT, "micropython_port", "Makefile"), encoding="utf-8") as fh:
            text = fh.read()
        self.assertIn("CROSS_COMPILE ?= aarch64-elf-", text)
        self.assertRegex(text, r"(?m)^CC = \$\(CROSS_COMPILE\)gcc$")
        self.assertNotRegex(text, r"(?m)^CC = aarch64-elf-gcc$")

    def test_no_unpinned_clone_or_submodule_advice_remains(self):
        with open(os.path.join(ROOT, "Makefile"), encoding="utf-8") as fh:
            make = fh.read()
        self.assertNotIn("git clone --depth 1 https://github.com/micropython/micropython.git", make)
        with open(os.path.join(ROOT, "build.rs"), encoding="utf-8") as fh:
            build = fh.read()
        self.assertIn("scripts/fetch_micropython.sh", build)
        self.assertNotIn("git submodule update --init third_party/micropython", build)


if __name__ == "__main__":
    unittest.main()
