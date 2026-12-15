#!/usr/bin/env python3
"""The Python profile validator (tools/nxss_check.py --profile) and the
device's Rust parser (src/kernel/sensor_profile.rs) must agree.  This runs the
Python side over tests/fixtures/sensor_profile/ against expected.json; the
Rust side is the host test in tests/medical_gui_tests.rs.  Part of
`make test-nxss-kit`."""
import json
import os
import sys

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
sys.path.insert(0, os.path.join(REPO, "tools"))
import nxss_check  # noqa: E402

D = os.path.join(REPO, "tests", "fixtures", "sensor_profile")


def read(name):
    with open(os.path.join(D, name + ".json"), encoding="utf-8") as fh:
        return fh.read()


def main():
    expected = json.load(open(os.path.join(D, "expected.json")))
    failures = []
    if nxss_check.validate_profiles(read("good")) is not None:
        failures.append("good.json should be valid")
    for name, code in expected.items():
        got = nxss_check.validate_profiles(read(name))
        if not got or got[0] != code:
            failures.append(f"{name}: expected {code}, got {got}")
    on_disk = {f[:-5] for f in os.listdir(D) if f.startswith("bad_") and f.endswith(".json")}
    if on_disk != set(expected):
        failures.append(f"fixtures and expected.json differ: {sorted(on_disk ^ set(expected))}")
    shipped = open(os.path.join(REPO, "assets", "sensor_profiles.json"), encoding="utf-8").read()
    if nxss_check.validate_profiles(shipped) is not None:
        failures.append("assets/sensor_profiles.json is invalid")
    for f in failures:
        print("FAIL", f)
    print("sensor profile fixtures:", "FAIL" if failures else f"PASS ({len(expected)} bad + good + shipped)")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
