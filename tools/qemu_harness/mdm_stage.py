#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""Write the guest files `make test-mdm`, `make test-mdm-lock` and `make
test-mdm-sync` and `make test-bt-policy` stage onto their disks: an app, and signed management profiles under /var/mdmtest/, each
signed for the device path /var/nxmdm/incoming/profile.conf, plus ones the
device must refuse.

    mdm_stage.py <root-dir> <key-dir> [lock|sync|bt]

`sync`: the profiles go to <key-dir>/profiles, for the service instead of the disk

<key-dir> holds throwaway pairs made by the Makefile target for this run:
`mgmt`, `next` and `config`, each as <name>.pem (Ed25519) and <name>-pq.pem
(ML-DSA-65).
"""
import hashlib
import pathlib
import shutil
import subprocess
import sys

REPO = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "tools"))
import nxmdm  # noqa: E402
import py_app  # noqa: E402

APP = "ward-app"
APP_SOURCE = "print('mdm ran the app')\n"
BED = "ward3-bed2"


def profiles(digest: str) -> dict[str, str]:
    startup = APP
    p1 = nxmdm.render(BED, 5, startup, [APP, "missing-app"], [f"1 run-app {APP}"])
    past = "\n".join("expires 2026-01-01T00:00Z" if line.startswith("expires ") else line
                     for line in nxmdm.render(BED, 9, None, []).split("\n"))
    return {
        # Startup app, one app present and one missing, one command.
        "p1": p1,
        # Command 1 again (must not run twice), a restart, and one behind it.
        "p2": nxmdm.render(BED, 6, startup, [f"{APP}={digest}"],
                           [f"1 run-app {APP}", "2 reboot", f"3 run-app {APP}"]),
        # Signed with the site's next key.  Names other code for the app.
        # Its commands fail: one app is not there, the other raises, the third
        # is not the code this profile names.
        "p3": nxmdm.render(BED, 7, None, [f"{APP}={'0' * 64}"],
                           ["4 run-app missing-app", "5 run-app broken-app", f"6 run-app {APP}"]),
        "other": nxmdm.render("ward9-bed9", 9, None, []),
        "old": nxmdm.render("*", 3, "off", []),
        "past": past,
        # Correctly signed, but a verb this version does not have.
        "wipe": nxmdm.render(BED, 9, None, []).replace("end\n", "command 9 wipe\nend\n"),
        # A good profile, but by the key for configuration files.
        "config": nxmdm.render(BED, 9, None, []),
    }


def lock_profiles() -> dict[str, str]:
    """For `make test-mdm-lock`."""
    return {
        "lock1": nxmdm.render(BED, 5, APP, [APP], [f"1 run-app {APP}", "2 reboot"], lock="on"),
        "lock2": nxmdm.render(BED, 6, None, [], lock="on"),
        "free": nxmdm.render(BED, 7, None, [], lock="off"),
        # Locked, and its app is to run whatever happens.
        "keep": nxmdm.render(BED, 8, f"keep:{APP}", [], lock="on"),
    }


def sync_profiles() -> dict[str, str]:
    """For `make test-mdm-sync`: signed as a hospital does, for the upload."""
    return {
        "s5": nxmdm.render(BED, 5, None, [APP], [f"1 run-app {APP}"]),
        "s6": nxmdm.render(BED, 6, None, [APP]),
        "s7": nxmdm.render(BED, 7, None, [], lock="on"),
        "s8": nxmdm.render(BED, 8, None, [], lock="off"),
    }


def bt_profiles() -> dict[str, str]:
    """For `make test-bt-policy`, in the order they are delivered."""
    this, other = "c0:ff:ee:00:00:01", "c0:ff:ee:00:00:02"
    policies = {
        "high": {"on": True, "level": "high", "sensors": [this]},
        "other": {"on": True, "level": "high", "sensors": [other]},
        "again": {"on": True, "level": "high", "sensors": [this]},
        "dark": {"on": False, "level": "high", "sensors": [this]},
        "light": {"on": True, "level": "high", "sensors": [this]},
        "standard": {"on": True, "level": "standard", "sensors": [this]},
        "strict": {"on": True, "level": "high", "sensors": [this]},
        "stricter": {"on": True, "level": "high", "sensors": [this]},
        "released": "unmanaged",
        "retaken": {"on": True, "level": "high", "sensors": [this]},
        "basic": {"on": True, "level": "basic", "sensors": [this]},
        "unmanaged": "unmanaged",
        "late": {"on": True, "level": "high", "sensors": [this]},
        "later": {"on": True, "level": "high", "sensors": [other]},
    }
    return {name: nxmdm.render(BED, seq, None, [], bluetooth=policy)
            for seq, (name, policy) in enumerate(policies.items(), 5)}


# The signature counter is its own replay floor on the device (signed_conf),
# apart from the profile's `seq`: it rises in the order the scenario delivers
# the files, so each refusal is the profile check's own and not the signature
# layer's.
COUNTERS = {"p1": 5, "other": 6, "old": 7, "wipe": 8, "past": 9, "config": 10, "p2": 11, "p3": 12,
            "lock1": 5, "lock2": 6, "free": 7, "keep": 8}


def main(root_text: str, key_text: str, part: str = "") -> None:
    root, keys = pathlib.Path(root_text), pathlib.Path(key_text)
    app = root / "sandbox" / APP
    app.mkdir(parents=True, exist_ok=True)
    (app / "main.py").write_text(APP_SOURCE)
    broken = root / "sandbox" / "broken-app"
    broken.mkdir(parents=True, exist_ok=True)
    (broken / "main.py").write_text("raise ValueError('mdm broken app')\n")
    out = root / "var" / "mdmtest"
    if part == "lock":
        texts = lock_profiles()
    elif part == "sync":
        texts, out = sync_profiles(), keys / "profiles"
    elif part == "bt":
        texts = bt_profiles()
    else:
        texts = profiles(hashlib.sha256(py_app.text(str(app))).hexdigest())
    out.mkdir(parents=True, exist_ok=True)
    for place, (name, text) in enumerate(texts.items(), 5):
        if name != "wipe":
            nxmdm.parse(text)
        path = out / f"{name}.conf"
        path.write_text(text)
        key = {"p3": "next", "config": "config"}.get(name, "mgmt")
        role = "config" if name == "config" else "management"
        if part == "sync":
            assert nxmdm.main(["sign", str(path), "--key", str(keys / "mgmt.pem"),
                               "--mldsa-key", str(keys / "mgmt-pq.pem")]) == 0
            continue
        subprocess.run(
            [sys.executable, str(REPO / "tools" / "sign_config.py"), "sign",
             "--key", str(keys / f"{key}.pem"), "--mldsa-key", str(keys / f"{key}-pq.pem"),
             "--file", str(path), "--device-path", nxmdm.DEVICE_PATH, "--role", role,
             "--counter", str(place if part == "bt" else COUNTERS[name])],
            check=True, stdout=subprocess.DEVNULL)
    if part:
        return
    # p1's signature over other bytes.
    (out / "tamper.conf").write_text(texts["p1"].replace("missing-app", "stock-count"))
    shutil.copy(out / "p1.conf.sig", out / "tamper.conf.sig")


if __name__ == "__main__":
    main(*sys.argv[1:])
