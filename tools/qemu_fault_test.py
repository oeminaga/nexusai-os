#!/usr/bin/env python3
"""QEMU regression driver for the FAULT workstream (2026-09-29).

Boots the fault-injection kernel under qemu-system-aarch64 with the serial
console on stdio, drives CLI verbs, and checks the reset-reason contract
across guest resets:

  * NO -no-reboot: a guest reset (PSCI SYSTEM_RESET or the watchdog)
    re-enters the kernel with guest RAM intact, which is what carries the
    .noinit reset record across the reset (kernel::fault).
  * -device i6300esb -action watchdog=reset: the QEMU stand-in for the
    RK3588 DW-WDT (drivers::wdt).

Usage: tools/qemu_fault_test.py --kernel <elf> [--log <path>] [--only NAME]...
       tools/qemu_fault_test.py --kernel <elf> --seed-gate
Exit status 0 = every selected scenario passed.
"""
import argparse
import queue
import subprocess
import sys
import threading
import time

BANNER = "NexusAI OS: uart cli ready"
BOOT_TIMEOUT = 120.0
CONTEXT = {}


class Guest:
    def __init__(self, kernel, log_path, smp=4):
        self.cmd = [
            "qemu-system-aarch64", "-M", "virt", "-cpu", "max",  # ENT (2026-09-29): HIPAA kernels halt without FEAT_RNG
            "-smp", str(smp), "-m", "512M",
            "-display", "none", "-monitor", "none",
            "-device", "virtio-gpu-pci",
            "-device", "i6300esb", "-action", "watchdog=reset",
            "-serial", "stdio", "-kernel", kernel,
        ]
        self.log = open(log_path, "a", encoding="utf-8") if log_path else None
        self.lines = queue.Queue()
        self.history = []
        self.proc = subprocess.Popen(
            self.cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT)
        threading.Thread(target=self._pump, daemon=True).start()

    def _pump(self):
        buf = bytearray()
        while True:
            ch = self.proc.stdout.read(1)
            if not ch:
                break
            if ch == b"\n":
                line = buf.decode("utf-8", "replace").rstrip("\r")
                buf.clear()
                if self.log:
                    self.log.write(line + "\n")
                    self.log.flush()
                self.history.append(line)
                self.lines.put(line)
            else:
                buf += ch

    def expect(self, needle, timeout):
        deadline = time.monotonic() + timeout
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise AssertionError(
                    f"timed out after {timeout:.0f}s waiting for {needle!r}")
            try:
                line = self.lines.get(timeout=remaining)
            except queue.Empty:
                continue
            if needle in line:
                return line

    def expect_absent(self, needle, seconds):
        deadline = time.monotonic() + seconds
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return
            try:
                line = self.lines.get(timeout=remaining)
            except queue.Empty:
                return
            if needle in line:
                raise AssertionError(f"unexpected {needle!r}: {line}")

    def seen(self, needle):
        return any(needle in line for line in self.history)

    def send(self, command):
        self.proc.stdin.write(command.encode("ascii") + b"\n")
        self.proc.stdin.flush()

    def drain(self):
        while True:
            try:
                self.lines.get_nowait()
            except queue.Empty:
                return

    def close(self):
        self.proc.kill()
        self.proc.wait(timeout=10)
        if self.log:
            self.log.close()


def boot(guest):
    guest.expect(BANNER, BOOT_TIMEOUT)
    time.sleep(1.0)


def status_expect(guest, needle):
    guest.drain()
    guest.send("fault status")
    return guest.expect(needle, 20)


def scenario_operator_reboot(guest):
    if not guest.seen("nexusai: last reset: cold-power-on"):
        raise AssertionError("first boot did not report cold-power-on")
    status_expect(guest, "fault: last-reset=cold-power-on streak=0")
    guest.send("reboot")
    guest.expect("nexusai: safe-reset reason=operator", 30)
    boot(guest)
    status_expect(guest, "fault: last-reset=operator streak=0")


def clear_streak(guest):
    guest.drain()
    guest.send("fault inject clear-streak")
    guest.expect("fault: streak cleared", 20)


def scenario_panic(guest):
    clear_streak(guest)
    guest.send("fault inject panic")
    guest.expect("PANIC raw loc=", 20)
    guest.expect("PANIC msg: fault-injection: operator-requested panic", 20)
    guest.expect("nexusai: safe-reset reason=panic", 20)
    boot(guest)
    status_expect(guest, "fault: last-reset=panic streak=1")
    guest.expect("msg=fault-injection: operator-requested panic", 10)


def scenario_oom(guest):
    clear_streak(guest)
    guest.send("fault inject oom")
    guest.expect("PANIC msg: memory allocation of", 20)
    guest.expect("nexusai: safe-reset reason=panic", 20)
    boot(guest)
    status_expect(guest, "fault: last-reset=panic")


def scenario_nested_panic(guest):
    clear_streak(guest)
    guest.send("fault inject nested")
    guest.expect("PANIC nested", 20)
    guest.expect("nexusai: safe-reset reason=panic", 20)
    boot(guest)
    status_expect(guest, "fault: last-reset=panic")


def scenario_brk(guest):
    # LLVM lowers UB traps and aborts to BRK; boot.S used to SKIP them and
    # resume at LR (review core-kernel-06).  Now fatal.
    clear_streak(guest)
    guest.send("fault inject brk")
    guest.expect("TRAP_EC=0x3c", 20)
    guest.expect("nexusai: safe-reset reason=fatal-trap", 30)
    boot(guest)
    status_expect(guest, "fault: last-reset=fatal-trap")
    guest.expect("esr=0x00000000F2000001", 10)


def scenario_data_abort(guest):
    clear_streak(guest)
    guest.send("fault inject abort")
    guest.expect("TRAP_EC=0x25", 20)
    guest.expect("nexusai: safe-reset reason=fatal-trap", 30)
    boot(guest)
    status_expect(guest, "fault: last-reset=fatal-trap")
    guest.expect("far=0x0000008000000000", 10)


def scenario_long_busy_no_reset(guest):
    # 40 s blocked inside one CLI command (IRQs live) is legitimate work:
    # longer than the 20 s watchdog, shorter than MAIN_LOOP_STALL_SECS.
    if not guest.seen("nexusai: watchdog: i6300esb armed timeout_ms=20000"):
        raise AssertionError("watchdog was not armed at boot")
    guest.drain()
    guest.send("fault inject busy 40")
    guest.expect("fault: busy done", 90)
    status_expect(guest, "fault: watchdog=i6300esb armed=1")


def scenario_watchdog_irqs_masked(guest):
    clear_streak(guest)
    guest.send("fault inject hang-irqoff")
    guest.expect("fault: hanging core 0 with IRQs masked", 20)
    boot(guest)
    status_expect(guest, "fault: last-reset=watchdog")


def scenario_watchdog_main_loop_stall(guest):
    clear_streak(guest)
    guest.send("fault inject stall-secs 5")
    guest.expect("fault: main-loop stall window=5 s", 20)
    guest.send("fault inject hang-irqon")
    guest.expect("fault: hanging core 0 with IRQs live", 20)
    boot(guest)
    status_expect(guest, "fault: last-reset=watchdog")


def scenario_boot_loop_safe_hold(guest):
    clear_streak(guest)
    # BOOT_LOOP_LIMIT = 5 (FAULT final review C1: above the OTA probation
    # tries, so a failed candidate can still roll back).
    for n in (1, 2, 3, 4):
        guest.send("fault inject panic")
        guest.expect("nexusai: safe-reset reason=panic", 20)
        boot(guest)
        status_expect(guest, f"fault: last-reset=panic streak={n}")
    guest.send("fault inject panic")
    guest.expect("nexusai: safe-reset reason=panic", 20)
    guest.expect("nexusai: SAFE-HOLD cause=boot-loop last=panic streak=5", BOOT_TIMEOUT)
    # The hold pets the watchdog itself: no reset for > one 20 s period.
    guest.expect_absent(BANNER, 30)


def scenario_supervisor_escalation(guest):
    status_expect(guest, "fault: svc service-io state=running")
    clear_streak(guest)
    guest.send("fault inject escalate")
    guest.expect("nexusai: safe-reset reason=supervisor-escalation", 20)
    boot(guest)
    status_expect(guest, "fault: last-reset=supervisor-escalation")
    guest.expect("msg=service-io", 10)


def scenario_smp_online(guest):
    if not guest.seen("nexusai: smp online entered=3/3 workers=0/0"):
        raise AssertionError("no smp readiness report for -smp 4")


def scenario_worker_trap(guest):
    # A separate 8-core guest: cores 4..7 become LLM matvec workers.  A trap
    # on a worker must reset the SYSTEM (recorded core != 0), not leave core
    # 0 waiting on a tile forever (review reliability-resilience-10).
    other = Guest(CONTEXT["kernel"], CONTEXT["log"], smp=8)
    try:
        boot(other)
        if not other.seen("workers=4/4"):
            raise AssertionError("8-core guest did not bring up 4 LLM workers")
        other.drain()
        other.send("fault inject worker-trap")
        other.expect("TRAP_EC=0x3c", 30)
        other.expect("nexusai: safe-reset reason=fatal-trap", 30)
        boot(other)
        line = status_expect(other, "fault: last-reset=fatal-trap")
        rec = other.expect("fault: record reason=fatal-trap core=", 10)
        if "core=0 " in rec:
            raise AssertionError(f"trap attributed to core 0: {rec} (after {line})")
    finally:
        other.close()


def scenario_serror_after_probes(guest):
    # FAULT final review I4: SError is unmasked only once kmain's driver
    # probes are done (end_boot_phase), so a latent async abort from a probe
    # cannot turn a previously working board into a boot loop.
    h = guest.history
    loaded = [i for i, l in enumerate(h) if "nexusai: boot modules loaded" in l]
    unmasked = [i for i, l in enumerate(h) if "nexusai: serror: unmasked" in l]
    if not loaded or not unmasked or unmasked[-1] < loaded[-1]:
        raise AssertionError("SError unmasked before the driver probes finished")


SCENARIOS = [
    ("operator_reboot", scenario_operator_reboot),
    ("panic", scenario_panic),
    ("oom", scenario_oom),
    ("nested_panic", scenario_nested_panic),
    ("brk", scenario_brk),
    ("data_abort", scenario_data_abort),
    ("long_busy_no_reset", scenario_long_busy_no_reset),
    ("watchdog_irqs_masked", scenario_watchdog_irqs_masked),
    ("watchdog_main_loop_stall", scenario_watchdog_main_loop_stall),
    ("supervisor_escalation", scenario_supervisor_escalation),
    ("smp_online", scenario_smp_online),
    ("serror_after_probes", scenario_serror_after_probes),
    ("worker_trap", scenario_worker_trap),
    ("boot_loop_safe_hold", scenario_boot_loop_safe_hold),
]


def run_seed_gate(args):
    guest = Guest(args.kernel, args.log)
    try:
        guest.expect("nexusai: SAFE-HOLD cause=seed-gate", BOOT_TIMEOUT)
        # The hold loop pets the watchdog: no reset for longer than one period.
        guest.expect_absent(BANNER, 30)
    except AssertionError as exc:
        print(f"test-fault-seed-gate: FAIL ({exc})", flush=True)
        return 1
    finally:
        guest.close()
    print("test-fault-seed-gate: PASS", flush=True)
    return 0


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--kernel", required=True)
    ap.add_argument("--log", default=None)
    ap.add_argument("--only", action="append", default=[])
    ap.add_argument("--seed-gate", action="store_true")
    args = ap.parse_args()
    CONTEXT["kernel"] = args.kernel
    CONTEXT["log"] = args.log
    if args.seed_gate:
        return run_seed_gate(args)
    selected = [(n, f) for (n, f) in SCENARIOS if not args.only or n in args.only]
    guest = Guest(args.kernel, args.log)
    failed = False
    try:
        boot(guest)
        for name, fn in selected:
            try:
                fn(guest)
                print(f"test-fault-response: {name}: PASS", flush=True)
            except AssertionError as exc:
                failed = True
                print(f"test-fault-response: {name}: FAIL ({exc})", flush=True)
                break  # later scenarios assume a booted guest in a known state
    finally:
        guest.close()
    if failed:
        return 1
    print("test-fault-response: PASS", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
