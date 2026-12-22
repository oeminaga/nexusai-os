"""test-rattle-app, second part: the Rattle examples meant for a board
(examples/rattleapps/{speed,guess,readings}) in the ordinary `wasm-apps`
kernel.  Boot 1: speed and guess need no manifest, readings is refused its
file.  Boot 2 (same disk): readings with a manifest that grants fs-read only.
"""
import os
import re
import tempfile
import time

from harness import PROMPT, QemuConsole, qemu_virt_argv
from stage_file import stage

from scenarios.rattle_app import _app, _module, _sign
from scenarios.wasm_app import REPO, _sign_fixtures


def run(kernel, log, cpu_args):
    apps = {name: _module(name) for name in ("speed", "peak", "guess", "readings")}
    with open(os.path.join(REPO, "examples", "rattleapps", "readings", "readings.csv"), "rb") as fh:
        table = fh.read()
    with tempfile.TemporaryDirectory(prefix="rattle-examples-") as tmp:
        disk = os.path.join(tmp, "disk.img")
        with open(disk, "wb") as fh:
            fh.truncate(128 * 1024 * 1024)
        argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
            "-device", "virtio-gpu-pci",
            "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
            "-device", "virtio-blk-pci,drive=vdisk0",
        ])
        signed = _sign_fixtures(tmp, apps["speed"])
        manifest = _sign(tmp, "readings", apps["readings"], 43, "fs-read")
        with QemuConsole(argv, log) as con:
            con.boot(timeout=120)
            for name, module in apps.items():
                stage(con, f"/opt/nxapps/{name}.wasm", module)
            con.run("mkdir /sandbox/readings", timeout=30)
            stage(con, "/sandbox/readings/readings.csv", table)
            _speed(con)
            _app(con, "readings.csv", "Operation not permitted", "app: readings exited 1", app="readings")
            _app(con, "3 41 x 7", "not a number: x", "peak of 3 numbers: 41", "app: peak exited 0", app="peak")
            _guess(con)
            out = con.run("fs acl set rw /nexusai-ops", timeout=60)
            assert "fs acl: set" in out, out[-300:]
            con.run("mkdir /nexusai-ops", timeout=30)
            con.run("mkdir /nexusai-ops/keys", timeout=30)
            # The way the guide gives for a board: `nxdev push` reaches /var
            # only, the operator copies the keys and closes the folder again.
            for name, key in (("sandbox.pub.raw", signed["pub"]), ("sandbox_mldsa65.pub", signed["pq_pub"])):
                stage(con, f"/var/{name}", key)
                con.run(f"cp /var/{name} /nexusai-ops/keys/{name}", timeout=30)
            con.run("fs acl remove /nexusai-ops", timeout=30)
            out = con.run("cp /var/sandbox.pub.raw /nexusai-ops/keys/other", timeout=30)
            assert "other" not in con.run("ls /nexusai-ops/keys", timeout=30), out[-300:]
            stage(con, "/opt/nxapps/readings.nsmf", manifest)
        with QemuConsole(argv, log + ".boot2") as con:
            con.boot(timeout=120)
            _app(con, "readings.csv", "08:00", "7 readings: lowest 20.5, highest 24.0, mean 22.40",
                 "1 lines skipped", "app: readings exited 0", app="readings")


def _speed(con):
    out = _app(con, "", "answer 17984 correct", "answer 20000 correct", "answer 3141593 correct",
               "app: speed exited 0", app="speed")
    # 0 ms means the build moved the work out of the timed part.
    times = [int(t) for t in re.findall(r"(?:primes|sort|pi): (\d+) ms", out)]
    assert len(times) == 3 and min(times) > 0, out[-500:]


def _guess(con):
    con.send_line("app run guess")
    con.expect(r"Press Enter and I pick", 60)
    time.sleep(1)
    con.send_line("")
    low, high = 1, 100
    for _ in range(8):
        con.expect(r"your guess: ", 60)
        middle = (low + high) // 2
        con.send_line(str(middle))
        said = con.expect(r"(higher|lower|yes, \d+ - you needed \d+ tries)", 60).group(1)
        if said.startswith("yes"):
            break
        low, high = (middle + 1, high) if said == "higher" else (low, middle - 1)
    else:
        raise AssertionError("guess: not found in 8 tries")
    con.expect(r"app: guess exited 0", 60)
    con.expect(PROMPT, 60)
