"""test-repl: interactive MicroPython REPL over the serial console.

Covers the REPL rework: entry banner, multiline blocks with the ` py... `
continuation prompt and blank-line termination, Tab completion of a native
module's members (`onnx.` + Tab lists run/inspect/run_verbose/...), per-mode
history (a shell command must never be recalled inside the REPL), submission
of a recalled entry, and kernel persistence of the history to
/var/log/console-command-history.log with `sh\t` / `py\t` prefixes.

Prompt-driven like scenarios/cli.py.  The Up-arrow recall and the Tab key are
injected as raw bytes (ESC [ A / \t) because QemuConsole.send_line always
appends a newline; send_raw below is the smallest scenario-local helper for
that.
"""
from harness import PROMPT, QemuConsole, qemu_virt_argv

PY_PROMPT = r" py>>> "
PY_CONT = r" py\.\.\. "
RESULT_42 = r"(?m)^42\s*$"
BANNER_HINT = r"nexusdoc\.help"

# No Python error may surface anywhere in the session (the blank line must
# execute the block cleanly, and the recalled entry must re-evaluate).  The
# import-path debug trace (2026-05-31 GC instrumentation, gated default-OFF
# 2026-10-23) must never reach the operator console.
FORBIDDEN = [
    (r"Traceback|SyntaxError", "REPL surfaced a Python error"),
    (r"MP_IMPORT_DIAG", "import-path debug trace leaked to the operator console"),
]


def send_raw(con: QemuConsole, data: bytes) -> None:
    """Raw-byte path for control sequences (Up arrow) — send_line adds \n."""
    con._proc.stdin.write(data)
    con._proc.stdin.flush()


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        # Enter the REPL; the banner points at the nexusdoc shim.
        con.send_line("python")
        con.expect(BANNER_HINT, 60)
        # Multiline block: opener -> continuation prompt, body line -> still
        # continuation, blank line terminates and executes (prints nothing).
        con.send_line("def f(x):")
        con.expect(PY_CONT, 60)
        con.send_line("    return x * 2")
        con.expect(PY_CONT, 60)
        con.send_line("")
        con.expect(PY_PROMPT, 60)
        # The block is live: f(21) evaluates to 42 (same anchor cli.py uses).
        con.send_line("f(21)")
        con.expect(RESULT_42, 60)
        con.expect(PY_PROMPT, 60)
        # Leave the REPL, run one shell command, re-enter: the interleaved
        # shell entry must not leak into the REPL's history.
        con.send_line("exit()")
        con.expect(PROMPT, 60)
        con.run("echo histprobe", timeout=60)
        con.send_line("python")
        con.expect(BANNER_HINT, 60)
        # Up recalls the last PYTHON entry.  The redrawn line must read
        # ` py>>> f(21)` — if per-mode history leaked, this match never
        # happens (the recall would show the shell command instead).
        send_raw(con, b"\x1b[A")
        con.expect(r" py>>> f\(21\)", 60)
        # Submit the recalled entry.
        send_raw(con, b"\n")
        con.expect(RESULT_42, 60)
        con.expect(PY_PROMPT, 60)
        # Tab after `onnx.` must list the native module's members.  Regression
        # anchor for the 2026-10-23 fix: the C-side multi-match listing
        # (mp_repl_autocomplete via mp_plat_print) was dropped by the SBX-001
        # AuditWrite capability check because no script context was active on
        # the Tab path, so operators saw only a blank-line redraw.  Kept AFTER
        # the recall probe: the `import onnx` entry would otherwise become the
        # most recent py-history line and Up would recall it instead of f(21).
        send_raw(con, b"import onnx\n")
        con.expect(PY_PROMPT, 60)
        send_raw(con, b"onnx.\t")
        con.expect(r"precision_caps", 60)
        con.expect(r"run_verbose", 60)
        con.expect(PY_PROMPT, 60)
        # Clear the pending `onnx.` line so the next probe starts clean.
        send_raw(con, b"\x7f" * 5)
        # `mod.func(` + Tab prints the exact signature line (py_signature
        # table, 2026-10-23) and redraws the pending input.
        send_raw(con, b"onnx.get_precision(\t")
        con.expect(r"onnx\.get_precision\(\) ->", 60)
        con.expect(PY_PROMPT, 60)
        send_raw(con, b"\x7f" * 19)
        # A fully-typed `mod.func` + Tab (no paren) shows the same signature:
        # autocomplete has nothing to add, so the exact-table lookup fires.
        send_raw(con, b"onnx.inspect\t")
        con.expect(r"onnx\.inspect\(path\) ->", 60)
        con.expect(PY_PROMPT, 60)
        send_raw(con, b"\x7f" * 12)
        # A lexer-backed .py import must NOT leak the MP_IMPORT_DIAG trace
        # (covered by the FORBIDDEN assertion at the end).
        send_raw(con, b"import camera\n")
        con.expect(PY_PROMPT, 60)
        con.send_line("exit()")
        con.expect(PROMPT, 60)
        # Kernel-persisted history: one line per entry, mode prefix first.
        con.run("cat /var/log/console-command-history.log", timeout=60,
                expect=r"(?m)^py\tf\(21\)\s*$")
    for pattern, message in FORBIDDEN:
        con.assert_not_transcript(pattern, message)
