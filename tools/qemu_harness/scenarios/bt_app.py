"""test-bt, second part: apps read a Bluetooth sensor (2026-12-29).

Simulated sensor as in scenarios/bt.py, no radio.  An Admin switches the radio
on and pairs once at the console.  Then `app run`:
- `reader`, signed with the right `bluetooth`: scans, connects by itself, reads
  the protected record right after `connect` (the saved pairing is still being
  taken up), finds the heart rate by its id, subscribes and gets two values;
- `plain`, the same code without a manifest: the common rights hold the radio;
- `guide`, the example of docs/python_api/bluetooth.md as it stands there;
- `step1` .. `step5`, the samples of docs/development/bluetooth-python.md, and
  `site`, the sample of docs/site/get-started.html, and
  `bt-scan` + `heart-rate` of examples/nxtools (2026-12-30), the second one with
  the sensor's name typed into its window;
- `mute`, signed without that right: refused.
A signed app prints only with the right `audit-write`, so both hold it.
Boot 1 stages a throwaway trust anchor and the apps, boot 2 runs them.
"""
import html
import os
import subprocess
import sys
import tempfile
import time

from harness import QemuConsole, qemu_virt_argv
from qmp import Qmp
from stage_file import stage

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
BY = "--by lab Correct-Horse-7! 000000"
SLOW = 300  # PBKDF2 under TCG
READER = """
import bluetooth
try:
    found = bluetooth.scan(3)
    print('APP found', [d['addr'] for d in found if d['connectable']])
    with bluetooth.connect(found[0]['addr']) as dev:
        print('APP record', len(dev.read(12)))
        chars = dev.characteristics()
        rate = [c for c in chars if c['uuid'] == '2a37'][0]
        switch = [d for d in dev.descriptors(rate['handle'] + 1, rate['handle'] + 1)
                  if d['uuid'] == '2902'][0]
        dev.subscribe(switch['handle'])
        for i in range(2):
            handle, value = dev.wait_notification(5)
            print('APP rate', handle == rate['handle'], 60 <= value[1] <= 64)
    print('APP closed', bluetooth.status()['connections'])
except bluetooth.Denied as e:
    print('APP Denied', e.args[0])
except OSError as e:
    print('APP OSError', e.args[0])
"""
APPS = {"reader": (40, "bluetooth,audit-write"), "mute": (41, "audit-write"), "plain": None, "guide": None}
STEPS = tuple(f"step{n}" for n in range(1, 6))
EXAMPLES = ("bt-scan", "heart-rate")
APPS.update(dict.fromkeys(STEPS + EXAMPLES + ("site",)))


def _source(app):
    if app in EXAMPLES:
        with open(os.path.join(REPO, "examples", "nxtools", app, "main.py"), encoding="utf-8") as fh:
            return fh.read()
    if app == "site":
        with open(os.path.join(REPO, "docs", "site", "get-started.html"), encoding="utf-8") as fh:
            return "import bluetooth" + html.unescape(fh.read().split("import bluetooth", 1)[1].split("</code>")[0]) + "\n"
    if app != "guide" and app not in STEPS:
        return READER
    page, n = (("development", "bluetooth-python.md"), int(app[4:])) if app in STEPS else (("python_api", "bluetooth.md"), 1)
    with open(os.path.join(REPO, "docs", *page), encoding="utf-8") as fh:
        return fh.read().split("```python\n")[n].split("```")[0]


def _window(con, qmp, shot, name, seconds):
    """Run heart-rate, type a name, let it receive, close it with ESC."""
    con.send_line("app run heart-rate")
    time.sleep(8)
    for ch in name + "\n":
        qmp.tap({"-": "minus", "\n": "ret"}.get(ch, ch))
    time.sleep(seconds)
    qmp.screendump(shot)
    qmp.tap("esc")
    return int(con.expect(r"heart-rate: (\d+) values received", 60).group(1))


def _signed(td):
    def tool(name, *args):
        subprocess.run([sys.executable, os.path.join(REPO, "tools", name), *args], check=True, capture_output=True)

    def path(name):
        return os.path.join(td, name)

    def read(name):
        with open(path(name), "rb") as fh:
            return fh.read()

    tool("sign_sandbox_manifest.py", "keygen", "--priv-out", path("a.priv"), "--pub-out", path("a.pub"))
    tool("sign_ota_manifest.py", "keygen", "--algorithm", "ml-dsa-65", "--out", path("pq.pem"))
    out = {}
    for app, signed in APPS.items():
        os.makedirs(path(app))
        with open(os.path.join(path(app), "main.py"), "w") as fh:
            fh.write(_source(app))
        if signed:
            tool("py_app.py", "sign", path(app), "--key", path("a.priv"), "--pq-key", path("pq.pem"), "--script-id",
                 str(signed[0]), "--version", "1", "--caps", signed[1], "--out", path(app + ".nsmf"))
            out[app] = read(app + ".nsmf")
    return out, read("a.pub"), read("pq.pub")


def run(kernel, log, cpu_args):
    disk = os.path.join(REPO, ".state", "bt-app-test.img")
    with open(disk, "wb") as fh:
        fh.truncate(128 * 1024 * 1024)
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ])
    with tempfile.TemporaryDirectory(prefix="bt-app-") as td:
        manifests, pub, pq = _signed(td)
    with QemuConsole(argv, f"{log}.app1") as con:
        con.boot(timeout=300)
        con.run("fs acl set rw /nexusai-ops", 60)
        for d in ("/nexusai-ops", "/nexusai-ops/keys", "/opt/nxapps", "/sandbox"):
            con.run(f"mkdir {d}", 30)
        stage(con, "/nexusai-ops/keys/sandbox.pub.raw", pub)
        stage(con, "/nexusai-ops/keys/sandbox_mldsa65.pub", pq)
        for app in APPS:
            con.run(f"mkdir /sandbox/{app}", 30)
            stage(con, f"/sandbox/{app}/main.py", _source(app).encode())
        for app, blob in manifests.items():
            stage(con, f"/opt/nxapps/{app}.py.nsmf", blob)
    sock = os.path.join(tempfile.mkdtemp(prefix="btq"), "qmp.sock")
    argv += ["-device", "virtio-keyboard-pci", "-qmp", f"unix:{sock},server=on,wait=off"]
    with QemuConsole(argv, f"{log}.app2") as con:
        con.boot(timeout=300)
        qmp = Qmp(sock)

        def want(line, *words, timeout=SLOW):
            out = con.run(line, timeout)
            for w in words:
                assert w in out, f"{line!r}: want {w!r}: {out[-1200:]}"

        want("user add lab admin Correct-Horse-7!")
        want("user confirm lab Correct-Horse-7! 000000", "user: lab active")
        want("app run reader", "APP OSError 19")  # nobody switched it on
        want("app run bt-scan", "Bluetooth is off")
        want(f"bt on {BY}", "bt: on (saved)")
        want("bt scan 3", "NX-HRM")
        want("bt connect #1", "connection 0")
        want(f"bt pair 0 {BY}", "must show")
        want("bt confirm 0 yes", "identity is proven")
        want("bt disconnect 0", "bt: disconnected")
        good = ("APP found ['c0:ff:ee:00:00:01']", "APP record 300", "APP rate True True", "APP closed []")
        want("app run reader", *good)
        want("app run plain", *good)
        want("app run guide", "bpm 6")
        want("app run mute", "APP Denied 13")
        want("app run step1", "c0:ff:ee:00:00:01", "NX-HRM")
        want("app run step2", "3 2a00 read", "6 2a37 live", "read, write")
        want("app run step3", "worn on: chest")
        want("app run step4", "bpm 6")
        want("app run site", "bpm 6")
        want("app run bt-scan", "NX-HRM", "1 with a name")
        shot = os.path.join(REPO, ".state", "bt-heart-rate.ppm")
        got = _window(con, qmp, shot, "nx-hrm", 14)
        assert got >= 3, f"heart-rate received {got} values"
        assert _window(con, qmp, shot + ".none", "nobody", 10) == 0, "connected to a sensor with another name"
        want("app run reader", *good)
        want("app run step5", "sent, now: b'Hello from NexusAI OS'")  # last: it changes the record
        qmp.close()
    print("bt_app: PASS")
