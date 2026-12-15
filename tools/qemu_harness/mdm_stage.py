#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""Write the guest files `make test-mdm` stages onto its disk: signed
management profiles under /var/mdmtest/, each signed for the device path
/var/nxmdm/incoming/profile.conf, plus ones the device must refuse.

    mdm_stage.py <root-dir> <config-signing-key.pem>

The key is a throwaway made by the Makefile target for this run.
"""
import pathlib
import shutil
import subprocess
import sys

REPO = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "tools"))
import nxmdm  # noqa: E402

PROFILES = {
    # Startup app, one app present and one missing, one command.
    "p1": ("nxmdm 1\ndevice ward3-bed2\nseq 5\nstartup app door-alert\nrequire app door-alert\n"
           "require app missing-app\ncommand 1 run-app door-alert\nend\n"),
    # Command 1 again (must not run twice) and a reboot.
    "p2": ("nxmdm 1\ndevice ward3-bed2\nseq 6\nstartup app door-alert\nrequire app door-alert\n"
           "command 1 run-app door-alert\ncommand 2 reboot\nend\n"),
    "other": "nxmdm 1\ndevice ward9-bed9\nseq 9\nend\n",
    "old": "nxmdm 1\ndevice *\nseq 3\nstartup off\nend\n",
    # Correctly signed, but a verb this version does not have.
    "wipe": "nxmdm 1\ndevice *\nseq 9\ncommand 9 wipe\nend\n",
}

COUNTERS = {"p1": 5, "other": 6, "old": 7, "wipe": 8, "p2": 9}


def main(root_text: str, key: str) -> None:
    out = pathlib.Path(root_text) / "var" / "mdmtest"
    out.mkdir(parents=True, exist_ok=True)
    for name, text in PROFILES.items():
        if name != "wipe":
            nxmdm.parse(text)
        path = out / f"{name}.conf"
        path.write_text(text)
        # The signature counter is its own replay floor on the device
        # (signed_conf), apart from the profile's `seq`: it rises in the
        # order the scenario delivers the files, so each refusal below is
        # the profile check's own and not the signature layer's.
        seq = COUNTERS[name]
        subprocess.run(
            [sys.executable, str(REPO / "tools" / "sign_config.py"), "sign", "--key", key,
             "--file", str(path), "--device-path", nxmdm.DEVICE_PATH, "--role", "config",
             "--allow-classical", "--counter", str(seq)],
            check=True, stdout=subprocess.DEVNULL)
    # p1's signature over other bytes.
    tampered = out / "tamper.conf"
    tampered.write_text(PROFILES["p1"].replace("door-alert\nrequire", "stock-count\nrequire", 1))
    shutil.copy(out / "p1.conf.sig", out / "tamper.conf.sig")


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
