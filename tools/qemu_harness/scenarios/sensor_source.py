"""test-sensor-source: an operator-connected sensor end to end (2026-11-30).

The in-kernel emulated NXSS sensor (QEMU builds only) through the real host
session, the real service pump and the real vitals bus:

- `vitals source add emulator` only LOOKS: it reports what the sensor says it
  is and feeds nothing until `vitals source confirm`,
- after confirm the readings are on the bus with origin `sensor`,
- a value below the alarm limit is still shown (the no-alarm rule itself is
  pinned by the host test `sensor_origin_is_shown_but_never_alarms`),
- finger off shows `---`, finger on brings the value back,
- the simulator is refused on a sensor-fed bed,
- `monitor icu_bedside sources` lists the screen's inputs and what feeds each
  (nothing, then the sensor, then the simulator),
- `vitals source remove` unbinds, and the simulator starts again,
- boot 2 (same disk): a confirmed binding is restored without a new
  confirmation because the same sensor answers, and a removed one is not.
"""
import os
import re
import time

from harness import QemuConsole, qemu_virt_argv


def ask(con, line, pattern):
    """Send `line` and wait for `pattern`.  Not `con.run`: a `%` reading
    (`spo2 97 % ok`) contains the harness's prompt marker ` % `."""
    con.send_line(line)
    con.expect(pattern, 60)


REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))


def run(kernel, log, cpu_args):
    state = os.path.join(REPO, ".state")
    os.makedirs(state, exist_ok=True)
    disk = os.path.join(state, "sensor-source-test.img")
    with open(disk, "wb") as fh:  # blank: no saved binding
        fh.truncate(128 * 1024 * 1024)
    # This build requires a display device (it refuses to boot without one).
    extra = [
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ]
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=extra)
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)

        out = con.run("vitals source list", timeout=60)
        assert "vitals: no sensor source bound" in out, out
        out = con.run("vitals source add nosuch", timeout=60)
        assert "vitals: no such sensor port nosuch; this build has: emulator" in out, out
        out = con.run("vitals source confirm", timeout=60)
        assert "vitals: source: nothing-found" in out, out

        # The template names its inputs; nothing feeds them yet.
        out = con.run("monitor icu_bedside sources", timeout=60)
        assert "monitor: icu_bedside shows" in out, out
        assert re.search(r"spo2\s+nothing connected", out), out
        assert re.search(r"input\(s\) have no source:.*spo2", out), out
        assert "vitals source wizard" in out, out
        out = con.run("monitor nosuchscreen sources", timeout=60)
        assert "monitor: no such preset nosuchscreen" in out, out
        out = con.run("monitor icu_bedside sources bogus", timeout=60)
        assert "monitor: usage monitor <preset> sources [bed=N]" in out, out

        # Look only: nothing reaches the bus before the operator confirms.
        out = con.run("vitals source add emulator", timeout=60)
        assert "vitals: found NexusAI NXSS emulator serial EMU-0001" in out, out
        assert "vitals: it will feed spo2 pr pleth on bed0" in out, out
        assert "UNVERIFIED SOURCE" in out and "never raise an alarm" in out, out
        time.sleep(2)
        ask(con, "vitals show spo2", r"spo2 --- % disconnected")
        out = con.run("vitals source list", timeout=60)
        assert "found (not confirmed)" in out, out

        out = con.run("vitals source confirm", timeout=60)
        assert "vitals: source connected on bed0" in out, out
        time.sleep(3)
        ask(con, "vitals status", r"spo2 97 % ok sensor")
        con.expect(r"pr 72 bpm ok sensor", 60)
        out = con.run("vitals source list", timeout=60)
        assert "streaming UNVERIFIED" in out, out
        assert "vitals: source feeds spo2 pr pleth" in out, out
        assert "dropped frames=0 values=0" in out, out

        # The screen's inputs now show their source; the rest are still open.
        out = con.run("monitor icu_bedside sources", timeout=60)
        for sig in ("spo2", "pleth"):  # icu_bedside does not name pr
            assert re.search(sig + r"\s+sensor \(UNVERIFIED\)\s+ok", out), (sig, out)
        assert re.search(r"hr\s+nothing connected", out), ("hr", out)
        assert "have no source:" in out, ("no missing list", out)
        assert "spo2" not in out.split("have no source:")[1], ("spo2 still listed missing", out)

        # One bed, one source.
        out = con.run("vitals sim start normal", timeout=60)
        assert "sensor-source-active" in out, out

        # Below both SpO2 limits: shown as it is.
        out = con.run("vitals source emu spo2 80", timeout=60)
        assert "vitals: emulator spo2 80" in out, out
        time.sleep(3)
        ask(con, "vitals show spo2", r"spo2 80 % ok")

        out = con.run("vitals source emu finger off", timeout=60)
        time.sleep(2)
        ask(con, "vitals show spo2", r"spo2 --- % lead_off")
        out = con.run("vitals source emu finger on", timeout=60)
        time.sleep(3)
        ask(con, "vitals show spo2", r"spo2 80 % ok")

        out = con.run("vitals source remove", timeout=60)
        assert "vitals: source removed from bed0" in out, out
        out = con.run("vitals source list", timeout=60)
        assert "vitals: no sensor source bound" in out, out
        out = con.run("vitals sim start normal", timeout=60)
        assert "vitals: sim normal started" in out, out
        time.sleep(2)
        out = con.run("monitor icu_bedside sources", timeout=60)
        assert re.search(r"hr\s+simulator\s+ok", out), out
        out = con.run("vitals sim stop", timeout=60)

        # Connect again and leave it connected across the reboot.
        out = con.run("vitals source add emulator", timeout=60)
        assert "vitals: found NexusAI NXSS emulator" in out, out
        out = con.run("vitals source confirm", timeout=60)
        assert "vitals: source connected on bed0" in out, out
        assert "vitals: saved; it reconnects after a reboot" in out, out

    # Boot 2, same disk: restored with no new confirmation.
    with QemuConsole(argv, log + ".boot2") as con:
        con.boot(timeout=300)
        deadline = time.monotonic() + 30
        while True:
            out = con.run("vitals source list", timeout=60)
            assert "NexusAI NXSS emulator serial EMU-0001 emulator bed0" in out, out
            if "streaming UNVERIFIED" in out:
                break
            assert time.monotonic() < deadline, f"saved sensor did not reconnect: {out}"
            time.sleep(1)
        time.sleep(2)
        ask(con, "vitals status", r"spo2 97 % ok sensor")
        out = con.run("vitals source remove", timeout=60)
        assert "vitals: source removed from bed0" in out, out

    # Boot 3: a removed binding stays removed.
    with QemuConsole(argv, log + ".boot3") as con:
        con.boot(timeout=300)
        out = con.run("vitals source list", timeout=60)
        assert "vitals: no sensor source bound" in out, out
    os.unlink(disk)
    print("sensor_source: PASS")
    return 0
