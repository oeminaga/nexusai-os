#!/usr/bin/env python3
"""Board-in-the-loop platform safety checks (release gate blocker 7).

Drives the Orange Pi 5B serial console, runs the checks that
`scripts/production-readiness-checks.sh` reads from
`docs/evidence/board/manifest.json`, saves each serial transcript under
`docs/evidence/board/logs/` and appends one manifest entry per check
(schema `nexusai-board-evidence/1`: check, result, commit, image, log).

The board must run the SAFETY TEST image of the commit under test:

    make image-orangepi-5b-safetytest      # = full image + SKELETON_WDT=1
                                           #   + FAULT_FEATURE=fault-injection
    # flash it, close any picocom on the port, then:
    python3 tools/board_safety_checks.py --port /dev/cu.usbserial-0001

Checks (the expected lines are the ones tools/qemu_fault_test.py proves
under QEMU, so a board result is comparable):

  reboot_command_resets       `reboot` -> safe-reset reason=operator, reboots,
                              `fault status` says last-reset=operator
  panic_persists_reason_and_resets
                              `fault inject panic` -> PANIC msg, reset,
                              `fault status` says last-reset=panic with the msg
  watchdog_reset_recovers     `fault inject hang-irqoff` -> board resets by
                              the hardware watchdog, last-reset=watchdog
  wallclock_set_from_ntp      `time sync` -> synced source=ntp (needs Ethernet)
  thermal_trip_throttles      NOT RUNNABLE: the kernel has no thermal
                              throttling policy yet (cpu_boost.rs is one-shot);
                              always recorded as fail with the reason.

A check is recorded `pass` only when every expected line appeared; the log
is kept either way.  Never edit the manifest by hand.  Controls: IEC 62304
5.7 (system testing evidence), SOC 2 CC7.1.
"""
from __future__ import annotations

import argparse
import datetime as dt
import json
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = ROOT / "docs/evidence/board/manifest.json"
LOG_DIR = ROOT / "docs/evidence/board/logs"
BANNER = "NexusAI OS: uart cli ready"
BOOT_TIMEOUT = 240.0


class Console:
    def __init__(self, port: str, baud: int, log: Path):
        import serial  # pyserial

        self.ser = serial.Serial(port, baud, timeout=0.2)
        self.log = log.open("w", encoding="utf-8")
        self.buf = ""
        self.seen: list[str] = []

    def _read(self) -> None:
        data = self.ser.read(4096)
        if not data:
            return
        text = data.decode("utf-8", "replace")
        self.log.write(text)
        self.log.flush()
        self.buf += text
        *lines, self.buf = self.buf.split("\n")
        self.seen.extend(line.rstrip("\r") for line in lines)

    def send(self, line: str) -> None:
        self.ser.write(line.encode() + b"\r")
        self.ser.flush()

    def expect(self, needle: str, timeout: float) -> bool:
        start_index = len(self.seen)
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            self._read()
            if any(needle in l for l in self.seen[start_index:]) or needle in self.buf:
                return True
        return False

    def close(self) -> None:
        self.log.close()
        self.ser.close()


def wait_boot(c: Console) -> bool:
    if not c.expect(BANNER, BOOT_TIMEOUT):
        return False
    time.sleep(2.0)
    return True


def fault_status(c: Console, needle: str) -> bool:
    c.send("fault status")
    return c.expect(needle, 20)


def check_reboot(c: Console) -> tuple[bool, str]:
    c.send("reboot")
    if not c.expect("nexusai: safe-reset reason=operator", 30):
        return False, "no safe-reset reason=operator"
    if not wait_boot(c):
        return False, "board did not come back after reboot"
    if not fault_status(c, "last-reset=operator"):
        return False, "fault status does not report last-reset=operator"
    return True, ""


def check_panic(c: Console) -> tuple[bool, str]:
    c.send("fault inject clear-streak")
    c.expect("fault: streak cleared", 20)
    c.send("fault inject panic")
    if not c.expect("PANIC msg: fault-injection: operator-requested panic", 20):
        return False, "no PANIC message (is this the safety test image?)"
    if not c.expect("nexusai: safe-reset reason=panic", 30):
        return False, "panic did not reset"
    if not wait_boot(c):
        return False, "board did not come back after the panic"
    if not fault_status(c, "last-reset=panic"):
        return False, "panic reason was not persisted across the reset"
    return True, ""


def check_watchdog(c: Console) -> tuple[bool, str]:
    c.send("fault status")
    if not c.expect("armed=1", 20):
        return False, "hardware watchdog not armed (build with SKELETON_WDT=1)"
    c.send("fault inject hang-irqoff")
    if not c.expect("fault: hanging core 0 with IRQs masked", 20):
        return False, "hang was not started"
    if not wait_boot(c):  # DW-WDT period is ~89 s from the first stage
        return False, "no reset within the boot timeout: watchdog did not fire"
    if not fault_status(c, "last-reset=watchdog"):
        return False, "reset happened but was not attributed to the watchdog"
    return True, ""


def check_ntp(c: Console) -> tuple[bool, str]:
    c.send("time sync")
    if not c.expect("time: synced source=ntp", 60):
        return False, "time sync did not succeed (Ethernet and NTP reachable?)"
    return True, ""


def check_thermal(_c: Console) -> tuple[bool, str]:
    return False, "not runnable: no thermal throttling policy in the kernel yet"


CHECKS = {
    "reboot_command_resets": check_reboot,
    "panic_persists_reason_and_resets": check_panic,
    "watchdog_reset_recovers": check_watchdog,
    "wallclock_set_from_ntp": check_ntp,
    "thermal_trip_throttles": check_thermal,
}


def git_commit() -> str:
    return subprocess.run(["git", "rev-parse", "HEAD"], cwd=ROOT,
                          capture_output=True, text=True).stdout.strip()


def record(check: str, ok: bool, note: str, image: str, log: Path) -> None:
    doc = json.loads(MANIFEST.read_text())
    doc.setdefault("entries", []).append({
        "check": check,
        "result": "pass" if ok else "fail",
        "commit": git_commit(),
        "image": image,
        "log": str(log.relative_to(ROOT)),
        "date": dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        **({"note": note} if note else {}),
    })
    MANIFEST.write_text(json.dumps(doc, indent=2) + "\n")


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--port", default="/dev/cu.usbserial-0001")
    ap.add_argument("--baud", type=int, default=1500000)
    ap.add_argument("--image", default=".state/rk3588-boot/nexusai-5b-safetytest.img",
                    help="image flashed on the board (recorded in the manifest)")
    ap.add_argument("--only", action="append", choices=sorted(CHECKS))
    ap.add_argument("--dry-run", action="store_true",
                    help="run but do not write the manifest")
    args = ap.parse_args()

    stamp = dt.datetime.now().strftime("%Y-%m-%d-%H%M%S")
    failed = 0
    for name in args.only or list(CHECKS):
        log = LOG_DIR / f"{stamp}-{name}.log"
        LOG_DIR.mkdir(parents=True, exist_ok=True)
        c = Console(args.port, args.baud, log)
        try:
            c.send("")  # wake the prompt; each check expects its own lines
            ok, note = CHECKS[name](c)
        finally:
            c.close()
        print(f"{'PASS' if ok else 'FAIL'} {name}{': ' + note if note else ''}  ({log.name})")
        failed += 0 if ok else 1
        if not args.dry_run:
            record(name, ok, note, args.image, log)
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
