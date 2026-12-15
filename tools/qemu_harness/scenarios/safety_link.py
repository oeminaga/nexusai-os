"""test-safety-host-link: the host end of the safety link, end to end (2026-11-21).

The kernel (feature `safety-link-qemu`) talks to `tools/safety_mcu_emu` - the
REAL alarm core driven by the kernel's vitals simulator - over the second
PL011 of the `virt` machine.  The emulator plays the safety MCU; its stderr
(`DISPLAY_FAIL on|off`) is the MCU's verdict on what this kernel put on the
screen.

Checked, in order:
- no MCU on the wire: `safety status` says the link is down;
- emulator started: link up, catalog digests match, the MCU's numerics reach
  the vitals bus as device-origin values, and the simulator is refused on
  the local bed;
- `monitor icu_bedside` open: the MCU accepts the render reports (no
  DISPLAY_FAIL past its 30 s boot grace) and the alarm bar has no
  high-priority ink;
- beats stop at 45 s (emulator time): ASYSTOLE reaches the alarm bar in the
  high-priority colour within the alarm delay, and the MCU still accepts the
  reports (the alarm is on screen);
- window closed: the MCU raises its display-failure alarm (nothing shows the
  alarm any more);
- emulator killed: the kernel stops offering the alarm list as current;
- emulator restarted: the link comes back by itself, without the old alarm.
"""
import os
import re
import subprocess
import tempfile
import time

from harness import QemuConsole, qemu_virt_argv
from qmp import Qmp

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
SCENARIO = os.path.join(REPO, ".agents/nexusai/medical/scenarios/normal.json")
TIMELINE = os.path.join(REPO, "tools/safety_mcu_emu/timelines/host_link.json")

# ui_engine prio_color(Prio::High) = 0xFFFF5252.
HIGH = (0xFF, 0x52, 0x52)
# The alarm bar is the first widget of icu_bedside: the top of the window.
BAR_ROWS = 140
# One ASYSTOLE at text scale 2 lights several hundred pixels; a quiet bar none.
HIGH_INK_MIN = 150
BEATS_STOP_S = 45
ASYSTOLE_S = 4


def _read_ppm(path):
    with open(path, "rb") as fh:
        data = fh.read()
    parts = data.split(b"\n", 3)
    w, h = map(int, parts[1].split())
    return w, h, parts[3][: w * h * 3]


def _high_ink(buf, w, rows):
    want = bytes(HIGH)
    band = buf[: rows * w * 3]
    return sum(1 for i in range(0, len(band) - 2, 3) if band[i : i + 3] == want)


class Emulator:
    """One run of safety_mcu_emu on the QEMU socket; stderr is kept."""

    def __init__(self, binary, sock, log_path, timeline=None):
        argv = [binary, "--unix", sock, SCENARIO] + ([timeline] if timeline else [])
        self.log_path = log_path
        self._log = open(log_path, "wb")
        self.started = time.monotonic()
        self._proc = subprocess.Popen(argv, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=self._log)

    def age(self):
        return time.monotonic() - self.started

    def wait_age(self, seconds):
        time.sleep(max(0.0, seconds - self.age()))

    def stderr(self):
        with open(self.log_path, "r", errors="replace") as fh:
            return fh.read()

    def display_fail(self):
        """Latest DISPLAY_FAIL verdict: True, False, or None (never printed)."""
        hits = re.findall(r"DISPLAY_FAIL (on|off)", self.stderr())
        return None if not hits else hits[-1] == "on"

    def alive(self):
        return self._proc.poll() is None

    def stop(self):
        if self._proc.poll() is None:
            self._proc.kill()
            self._proc.wait(timeout=10)
        self._log.close()


def _status(con):
    return con.run("safety status", timeout=60)


def _wait_status(con, pattern, timeout, what):
    deadline = time.monotonic() + timeout
    while True:
        out = _status(con)
        if re.search(pattern, out):
            return out
        assert time.monotonic() < deadline, f"{what}: {out}"
        time.sleep(1)


def run(kernel, log, cpu_args):
    emu_bin = os.environ.get("SAFETY_MCU_EMU")
    assert emu_bin and os.path.exists(emu_bin), "SAFETY_MCU_EMU must name the built emulator (make test-safety-host-link builds it)"
    tmp = tempfile.mkdtemp(prefix="sfl")
    qmp_sock = os.path.join(tmp, "qmp.sock")
    mcu_sock = os.path.join(tmp, "mcu.sock")
    out_dir = os.path.dirname(os.path.abspath(log))
    shots = os.path.join(out_dir, "safety-link-shots")
    os.makedirs(shots, exist_ok=True)
    extra = [
        "-device", "virtio-gpu-pci",
        "-device", "virtio-keyboard-pci",
        "-device", "virtio-mouse-pci",
        "-qmp", f"unix:{qmp_sock},server=on,wait=off",
        # The second -serial is the guest's pl011@9040000: the safety link.
        "-chardev", f"socket,id=mcu,path={mcu_sock},server=on,wait=off",
        "-serial", "chardev:mcu",
    ]
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=extra)
    emu = None
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        qmp = Qmp(qmp_sock)
        try:
            # 1. Nobody on the wire.
            out = _status(con)
            assert re.search(r"safety: link: (down|handshaking) transport=qemu-virt-uart1", out), out

            # 2. The MCU appears.
            emu = Emulator(emu_bin, mcu_sock, os.path.join(out_dir, "safety-link-emu-1.log"), TIMELINE)
            out = _wait_status(con, r"safety: link: up", 30, "link never came up")
            assert "catalog=match" in out, out
            out = _wait_status(con, r"safety: numerics: block=\d+ entries=9 published=[1-9]", 20, "numerics never reached the bus")
            out = con.run("vitals show hr", timeout=60)
            assert re.search(r"hr \d+ bpm ok", out), out
            out = con.run("vitals status", timeout=60)
            assert re.search(r"hr .*device", out), f"hr is not device-origin: {out}"
            out = con.run("vitals sim start normal", timeout=60)
            assert "device-source-active" in out, out

            # 3. The monitoring screen, well inside the MCU's 30 s boot grace.
            assert emu.age() < 22, f"too slow to open the window inside the boot grace ({emu.age():.0f} s)"
            con.send_line("monitor icu_bedside")
            emu.wait_age(38)
            assert emu.alive(), emu.stderr()
            assert emu.display_fail() is not True, f"the MCU rejected the screen:\n{emu.stderr()}"
            quiet = os.path.join(shots, "quiet.ppm")
            qmp.screendump(quiet)
            w, h, buf = _read_ppm(quiet)
            ink = _high_ink(buf, w, BAR_ROWS)
            print(f"safety-link: quiet alarm bar high-priority ink {ink} px")
            assert ink == 0, f"high-priority ink on a quiet alarm bar: {ink} px ({quiet})"

            # 4. Asystole: on the bar within the alarm delay (+ link, render
            # and screendump slack), and still accepted by the MCU.
            emu.wait_age(BEATS_STOP_S + ASYSTOLE_S + 4)
            alarm = os.path.join(shots, "asystole.ppm")
            qmp.screendump(alarm)
            w, h, buf = _read_ppm(alarm)
            ink = _high_ink(buf, w, BAR_ROWS)
            print(f"safety-link: asystole alarm bar high-priority ink {ink} px")
            assert ink >= HIGH_INK_MIN, f"ASYSTOLE not on the alarm bar: {ink} px of high-priority ink ({alarm})"
            emu.wait_age(BEATS_STOP_S + ASYSTOLE_S + 8)
            assert emu.display_fail() is not True, f"the MCU rejected the alarm screen:\n{emu.stderr()}"

            # 5. Window closed: nothing shows the alarm, the MCU must say so.
            qmp.tap("esc")
            con.expect(r" % ", 60)
            out = _status(con)
            assert re.search(r"safety: alarm: high id=0x0001 ASYSTOLE", out), out
            deadline = time.monotonic() + 15
            while emu.display_fail() is not True:
                assert time.monotonic() < deadline, f"no DISPLAY_FAIL after the window closed:\n{emu.stderr()}"
                time.sleep(0.5)

            # 6. The MCU dies: its alarm list is no longer offered as current.
            emu.stop()
            out = _wait_status(con, r"safety: link: (silent|down|handshaking)", 15, "link still up after the MCU died")
            assert "safety: alarms: not current" in out, out

            # 7. A restarted MCU is picked up without help, with a clean list.
            emu = Emulator(emu_bin, mcu_sock, os.path.join(out_dir, "safety-link-emu-2.log"))
            out = _wait_status(con, r"safety: link: up", 30, "link did not come back")
            out = _wait_status(con, r"safety: alarms: seq=\d+", 15, "no alarm list from the restarted MCU")
            assert "ASYSTOLE" not in out, out
        finally:
            if emu is not None:
                emu.stop()
            qmp.close()
