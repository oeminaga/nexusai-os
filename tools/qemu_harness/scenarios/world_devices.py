"""test-world-devices: device behaviour rows from a connected sensor to a model
(2026-12-26).

The emulated NXSS sensor is connected, confirmed and removed while
`agent world devices` records; the exported rows go through
tools/device_model.py.  Also: off at boot, an agent origin may neither switch
nor export, no measured value in a row, rows end when switched off.
"""
import os
import sys
import time

from harness import QemuConsole, qemu_virt_argv

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".."))
import device_model  # noqa: E402

DENIED = "world: denied: only the operator can change this"


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        out = con.run("agent world devices", timeout=60)
        assert "world: device recording off, 0 row(s)" in out, out
        for verb in ("on", "off", "export"):
            out = con.run(f"fault as-agent agent world devices {verb}", timeout=60)
            assert DENIED in out, (verb, out)
        assert "device recording off" in con.run("agent world devices", timeout=60)

        assert "world: device recording on" in con.run("agent world devices on", timeout=60)
        time.sleep(3)
        assert "vitals: found NexusAI" in con.run("vitals source add emulator", timeout=60)
        time.sleep(3)
        assert "source connected on bed0" in con.run("vitals source confirm", timeout=60)
        con.run("vitals source emu spo2 83", timeout=60)
        time.sleep(4)
        assert "source removed from bed0" in con.run("vitals source remove", timeout=60)
        time.sleep(3)
        out = con.run("agent world devices off", timeout=60)
        assert "world: device recording off" in out and " 0 lost" in out, out
        first = con.run("agent world devices export", timeout=60)
        time.sleep(3)
        again = con.run("agent world devices export", timeout=60)

    rows = [ln[ln.find("D1 ms="):].strip() for ln in first.splitlines() if "D1 ms=" in ln]
    assert len(rows) >= 4, first
    assert again.count("D1 ms=") == len(rows), "rows written while off"
    assert "=83" not in first, "a measured value reached a row"
    saved = str(log) + ".rows"
    with open(saved, "w", encoding="utf-8") as fh:
        fh.write("\n".join(rows) + "\n")
    seqs, bad = device_model.read_sequences([saved])
    assert bad == 0 and len(seqs) == 1, (bad, len(seqs))
    model = device_model.build(seqs)
    print("\n".join(device_model.report(model)))
    seen = {(t["fact"], t["from"], t["to"]) for t in model["transitions"]}
    for want in (("sensor.state", "none", "pending"), ("sensor.state", "pending", "confirmed"),
                 ("sensor.state", "confirmed", "none")):
        assert want in seen, (want, seen)
    print("world_devices: PASS")
    return 0
