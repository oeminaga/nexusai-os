#!/usr/bin/env python3
"""First-of-boot NPU wedge gate for the Orange Pi 5B — runs on SILICON, not QEMU.

Why this exists
---------------
The FIRST sequential INT8 submit after a boot can return the 0x300 DPU-done
pair while its int32 output buffer reads back all zeros: the compute never
ran.  User-visible fingerprint on the 5B console:

    root@DigiCyst ~ % llm infer 10 hello
    UGCNServer.ugc.noscript()          <- garbage, token 1 decoded from zeros
    root@DigiCyst ~ % llm infer 10 hello
    hello.                             <- every later boot-local run is fine

Nothing in the QEMU suites can see this: the stub NPU backend never takes the
hardware dispatch path at all.  So the gate has to run against the board.

Two independent oracles, both as the FIRST NPU command of a fresh boot:

  nxgraph  `ai nxgraph selftest` -> "NXGRAPH SELFTEST PASS".  Wedged boots
           report FAIL with max_rel ~= 0.616 (matvec 1 all-zero, matvec 2
           correct) -- the exact host-simulated "job 1 zero / job 2 correct"
           signature.  Cheap and numeric; this is the sharpest signal.

  infer    `llm infer <n> hello` three times.  Decode is greedy, so a healthy
           boot returns three BYTE-IDENTICAL completions.  A wedged boot
           differs on run 1 only.  Slower, but it gates the thing the user
           actually sees.

Both modes `reboot` first so the per-boot one-shots (clock boost, vdd_npu
ramp, reset pulse, first IOMMU-bypass force) are genuinely re-armed.  A soft
reboot is enough -- the primed flag is an AtomicBool in a freshly started
kernel.  It does NOT cut PMIC power; if the console is silent afterwards the
board needs a ~10 s physical unplug.

Usage
-----
    python3 tools/board_llm_firstboot_test.py                  # nxgraph mode
    python3 tools/board_llm_firstboot_test.py --mode infer
    python3 tools/board_llm_firstboot_test.py --mode both
    python3 tools/board_llm_firstboot_test.py --no-reboot      # already fresh

Nothing else may hold the port: `lsof /dev/cu.usbserial-0001` and kill any
interactive picocom first.

Exit status: 0 PASS, 1 FAIL (wedge reproduced), 2 harness/board error.
"""
import argparse
import fcntl
import os
import re
import select
import struct
import sys
import termios
import time

IOSSIOSPEED = 0x80045402

# Prompt as it looks AFTER ANSI stripping: "root@DigiCyst ~ % ".  The hostname
# is matched loosely so a renamed board still works.
PROMPT_RE = re.compile(r"root@[\w.-]+ [^\r\n]* % $")
ANSI_RE = re.compile(r"\x1b\[[0-9;?]*[a-zA-Z]")
# Emitted by the first-stage skeleton only after a real reset, past the DDR
# re-init — proof the soft reboot actually took, not just got scheduled.
RESET_MARKER_RE = re.compile(r"BootROM -> rkbin DDR")


def configure_port(fd: int, baud: int) -> None:
    """Raw 8N1 at an arbitrary baud — same IOSSIOSPEED idiom as
    tools/uart_console_macos.py (macOS termios cannot express 1.5 Mbaud)."""
    attrs = termios.tcgetattr(fd)
    attrs[0] = 0
    attrs[1] = 0
    attrs[2] = termios.CS8 | termios.CREAD | termios.CLOCAL
    attrs[3] = 0
    for flag_name in ("HUPCL", "PARENB", "CSTOPB", "CRTSCTS"):
        attrs[2] &= ~getattr(termios, flag_name, 0)
    attrs[4] = termios.B9600
    attrs[5] = termios.B9600
    termios.tcsetattr(fd, termios.TCSANOW, attrs)
    fcntl.ioctl(fd, IOSSIOSPEED, struct.pack("I", baud))
    termios.tcflush(fd, termios.TCIOFLUSH)


def strip_ansi(text: str) -> str:
    return ANSI_RE.sub("", text)


class Board:
    def __init__(self, port: str, baud: int, echo: bool):
        self.fd = os.open(port, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
        configure_port(self.fd, baud)
        self.echo = echo
        self.buf = ""

    def close(self) -> None:
        os.close(self.fd)

    def write(self, data: bytes) -> None:
        while data:
            try:
                data = data[os.write(self.fd, data):]
            except BlockingIOError:
                select.select([], [self.fd], [])

    def _pump(self, timeout: float) -> bool:
        """Read whatever is available. False if nothing arrived in `timeout`."""
        ready, _, _ = select.select([self.fd], [], [], timeout)
        if not ready:
            return False
        try:
            chunk = os.read(self.fd, 4096)
        except BlockingIOError:
            return False
        if not chunk:
            return False
        text = chunk.decode("utf-8", "replace")
        if self.echo:
            sys.stdout.write(text)
            sys.stdout.flush()
        self.buf += text
        return True

    def wait_for(self, pattern: "re.Pattern[str]", deadline: float, label: str) -> None:
        """Consume until `pattern` appears anywhere in the buffer."""
        while time.time() < deadline:
            self._pump(0.5)
            if pattern.search(strip_ansi(self.buf)):
                return
        raise TimeoutError(f"timed out waiting for {label}")

    def wait_prompt(self, deadline: float, label: str) -> str:
        """Consume until the shell prompt sits at the end of the buffer.

        The prompt has to be the LAST thing in the buffer, not merely present:
        `llm infer`'s spinner repaints its line continuously, and a
        prompt-appears-anywhere test would fire mid-inference and let the next
        command cancel the run in flight.  (That is exactly the bug in
        test_llm_real_hvf.expect's `-re {root.* % }`.)
        """
        while time.time() < deadline:
            self._pump(0.5)
            tail = strip_ansi(self.buf).replace("\r", "\n").split("\n")[-1]
            if PROMPT_RE.search(tail):
                out, self.buf = self.buf, ""
                return out
        raise TimeoutError(f"timed out waiting for prompt after {label}")

    def run(self, command: str, timeout: float) -> str:
        """Send a command, return its output with echo and prompt removed."""
        self.buf = ""
        self.write(command.encode() + b"\r")
        raw = self.wait_prompt(time.time() + timeout, command)
        lines = strip_ansi(raw).replace("\r\n", "\n").replace("\r", "\n").split("\n")
        # Drop the command echo (first line holding the command text) and the
        # trailing prompt line.
        if lines and command in lines[0]:
            lines = lines[1:]
        if lines and PROMPT_RE.search(lines[-1]):
            lines = lines[:-1]
        return "\n".join(lines).strip()


def reboot(board: Board, timeout: float) -> None:
    """Get a genuinely fresh boot.

    NOT via the `reboot` verb.  Soft reboot on this build is unreliable: it
    traps at `psci::system_reset+0x14` (the `smc #0` carrying PSCI
    SYSTEM_RESET, w0=0x84000009) with TRAP_EC=0x21 / ELR=FAR=0x6d7534 and
    freezes the board, sometimes wedging the PMIC so hard that only a
    physical unplug recovers it.  It is ALSO async when it does work — the
    shell prints "reboot scheduled" and redraws its prompt long before
    "system reset now" fires, so a prompt seen right after sending it is the
    PRE-reboot prompt and any command typed then lands mid-reset.

    Both failure modes are avoided the same way: pull the power.  A cold boot
    is the only thing that provably re-arms every per-boot one-shot anyway
    (clock boost, vdd_npu ramp, reset pulse, first IOMMU-bypass force), which
    is exactly what this test needs.
    """
    print()
    print("=" * 62)
    print("  POWER-CYCLE THE BOARD NOW: unplug for ~10 s, then plug back in.")
    print("  (Do NOT use the `reboot` verb — it traps at psci::system_reset")
    print("   on this build and can wedge the PMIC.)")
    print("=" * 62, flush=True)
    board.buf = ""
    board.wait_for(RESET_MARKER_RE, time.time() + timeout,
                   "the boot banner (waiting for you to power-cycle)")
    print("== boot detected, waiting for prompt ==", flush=True)
    board.wait_prompt(time.time() + timeout, "power-cycle")
    print("== board is up ==", flush=True)


def wait_model_loaded(board: Board, deadline: float) -> None:
    """Block until the LLM pack has finished loading off SD.

    `llm status` is a pure state read — it dispatches nothing to the NPU, so
    polling it does NOT consume the boot's first-dispatch one-shot that the
    test is here to exercise.
    """
    print("== waiting for the model pack to finish loading ==", flush=True)
    while time.time() < deadline:
        out = board.run("llm status", 120.0)
        if "LLM engine loaded=1" in out:
            print("== model loaded ==", flush=True)
            return
        time.sleep(5.0)
    raise TimeoutError("model pack did not finish loading")


def mode_nxgraph(board: Board, timeout: float) -> bool:
    out = board.run("ai nxgraph selftest", timeout)
    print(out)
    if "NXGRAPH SELFTEST PASS" in out:
        print("first-of-boot nxgraph selftest: PASS")
        return True
    m = re.search(r"max_rel=([\d.]+)", out)
    detail = f" (max_rel={m.group(1)})" if m else ""
    print(f"first-of-boot nxgraph selftest: FAIL{detail}")
    if m and abs(float(m.group(1)) - 0.616) < 0.05:
        print("  ^ matches the known first-of-boot silent-zero signature "
              "(matvec 1 all-zero, matvec 2 correct)")
    return False


def mode_infer(board: Board, tokens: int, runs: int, timeout: float) -> bool:
    """Greedy decode is deterministic, so every run of a healthy boot must be
    byte-identical.  Run 1 is the one under test; 2..n establish the truth."""
    answers = []
    for i in range(runs):
        out = board.run(f"llm infer {tokens} hello", timeout)
        # Keep only the model's text: drop the engine's own status chatter.
        body = "\n".join(
            ln for ln in out.split("\n")
            if ln.strip()
            and not ln.startswith("llm:")
            and not ln.startswith("cpu boost")
            and not ln.startswith("console:")
        ).strip()
        answers.append(body)
        print(f"  run {i + 1}: {body!r}")
    if len(set(answers)) == 1:
        print(f"first-of-boot infer: PASS (all {runs} completions identical)")
        return True
    print("first-of-boot infer: FAIL — run 1 differs from steady state")
    print(f"  run 1        : {answers[0]!r}")
    print(f"  steady state : {answers[1]!r}")
    return False


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--port", default="/dev/cu.usbserial-0001")
    ap.add_argument("--baud", type=int, default=1500000)
    ap.add_argument("--mode", choices=("nxgraph", "infer", "both"), default="nxgraph")
    ap.add_argument("--tokens", type=int, default=10, help="tokens per infer run")
    ap.add_argument("--runs", type=int, default=3, help="infer runs per boot")
    ap.add_argument("--no-reboot", action="store_true",
                    help="board is ALREADY freshly power-cycled and has run no NPU command")
    # A cold boot loads the ~1 GB model pack off the SD card before the
    # prompt appears; 180 s is not enough on a slow card.  Matches the
    # 600 s the QEMU real-model test allows for the same load.
    ap.add_argument("--boot-timeout", type=float, default=600.0)
    ap.add_argument("--cmd-timeout", type=float, default=300.0)
    ap.add_argument("--quiet", action="store_true", help="do not tee the raw console")
    args = ap.parse_args()

    try:
        board = Board(args.port, args.baud, echo=not args.quiet)
    except OSError as exc:
        print(f"board-llm-firstboot: cannot open {args.port}: {exc}", file=sys.stderr)
        print("  another process may hold it — `lsof " + args.port + "`", file=sys.stderr)
        return 2

    ok = True
    try:
        # Each oracle needs its OWN fresh boot: whichever runs first consumes
        # the one-shot warm-up token for that boot.
        modes = ["nxgraph", "infer"] if args.mode == "both" else [args.mode]
        for mode in modes:
            if not args.no_reboot:
                reboot(board, args.boot_timeout)
            elif len(modes) > 1:
                print("board-llm-firstboot: --no-reboot cannot serve two oracles "
                      "(the first consumes the boot)", file=sys.stderr)
                return 2
            print(f"== first NPU command of this boot: {mode} ==", flush=True)
            if mode == "nxgraph":
                ok &= mode_nxgraph(board, args.cmd_timeout)
            else:
                wait_model_loaded(board, time.time() + args.boot_timeout)
                ok &= mode_infer(board, args.tokens, args.runs, args.cmd_timeout)
    except TimeoutError as exc:
        print(f"board-llm-firstboot: {exc}", file=sys.stderr)
        print("  if the console is still emitting boot lines the board is merely\n"
              "  slow (the model pack loads off SD before the prompt) — raise\n"
              "  --boot-timeout.  A truly SILENT console means the board is\n"
              "  powered off or the PMIC is wedged (needs a ~10 s physical unplug).",
              file=sys.stderr)
        return 2
    finally:
        board.close()

    print("board-llm-firstboot: " + ("PASS" if ok else "FAIL"))
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
