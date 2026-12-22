"""test-rattle-app: a program written in Rattle in the Wasm app sandbox.

EXPERIMENTAL (spec 2026-12-21-rattle-apps-design.md).  The kernel is the
ordinary `wasm-apps` build: what is tested is that the module the host tool
makes (rattle-wasm + tools/rattle adapter) runs in it.  Boot 1: arguments,
exit status, panic, stack overflow, float remainder, sleep, stdin, Ctrl-C and
the time limit while it waits.  Boot 2 (same disk): the same module with a
signed manifest runs, and is refused once its bytes change.
"""
import os
import re
import tempfile
import time

from harness import PROMPT, QemuConsole, qemu_virt_argv
from stage_file import stage

from scenarios.wasm_app import REPO, _alive, _sign_fixtures

APP = "/opt/nxapps/tally"


def run(kernel, log, cpu_args):
    path = os.environ.get("NEXUSAI_TEST_RATTLE") or os.path.join(REPO, "target", "nxapps", "tally.wasm")
    with open(path, "rb") as fh:
        module = fh.read()
    with tempfile.TemporaryDirectory(prefix="rattle-app-") as tmp:
        disk = os.path.join(tmp, "disk.img")
        with open(disk, "wb") as fh:
            fh.truncate(128 * 1024 * 1024)
        argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
            "-device", "virtio-gpu-pci",
            "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
            "-device", "virtio-blk-pci,drive=vdisk0",
        ])
        signed = _sign_fixtures(tmp, module)
        with QemuConsole(argv, log) as con:
            con.boot(timeout=120)
            stage(con, APP + ".wasm", module)
            _unsigned(con)
            out = con.run("fs acl set rw /nexusai-ops", timeout=60)
            assert "fs acl: set" in out, out[-300:]
            con.run("mkdir /nexusai-ops", timeout=30)
            con.run("mkdir /nexusai-ops/keys", timeout=30)
            stage(con, "/nexusai-ops/keys/sandbox.pub.raw", signed["pub"])
            stage(con, "/nexusai-ops/keys/sandbox_mldsa65.pub", signed["pq_pub"])
            stage(con, APP + ".nsmf", signed["hello.nsmf"])
        with QemuConsole(argv, log + ".boot2") as con:
            con.boot(timeout=120)
            _signed(con)


def _app(con, args, *wanted, timeout=120):
    out = con.run(f"app run tally {args}".strip(), timeout=timeout)
    for text in wanted:
        assert text in out, f"app run tally {args}: no {text!r} in {out[-500:]}"
    return out


def _unsigned(con):
    out = con.run("app info tally", timeout=60)
    assert "manifest: none" in out and not re.search(r"stub|unlinked", out), out[-800:]
    _app(con, "", "0 numbers, sum of squares 0", "app: tally exited 0")
    _app(con, "3 4 5", "3 numbers, sum of squares 50", "app: tally exited 0")
    _app(con, "nope", "tally: not a number: nope", "app: tally exited 2")
    _app(con, "--exit", "app: tally exited 7")
    _app(con, "--panic", "asked to", "app: tally exited 132")
    _app(con, "--rem", "rem: 1 -1.5", "app: tally exited 0")
    _app(con, "--sleep", "slept: true", "app: tally exited 0")
    # The app's own stack check or the interpreter's limit, whichever is
    # first: the guest ends, the kernel does not.
    out = _app(con, "--deep", "app: tally ")
    assert re.search(r"app: tally (exited 132|trapped:)", out), out[-500:]
    _alive(con)

    con.send_line("app run tally --echo")
    con.expect(re.escape("app run tally --echo") + r"\n", 60)
    time.sleep(2)
    con.send_line("hi")
    con.expect(r"echo: hi", 60)
    con.expect(r"app: tally exited 0", 60)
    con.expect(PROMPT, 60)

    con.send_line("app run tally --echo")
    con.expect(re.escape("app run tally --echo") + r"\n", 60)
    time.sleep(2)
    con.send_raw(b"\x03")
    con.expect(r"app: tally interrupted", 60)
    con.expect(PROMPT, 60)

    out = con.run("app run --time 2 tally --echo", timeout=60)
    assert "app: tally timed out after 2 s" in out, out[-500:]
    _alive(con)
    out = con.run("audit verify", timeout=120)
    assert "audit: in-memory chain OK" in out and "audit: persisted chain OK" in out, out[-500:]


def _signed(con):
    out = con.run("app list", timeout=60)
    assert re.search(r"tally\s+\d+ B\s+sha256:[0-9a-f]{8}\s+signed", out), out[-500:]
    _app(con, "6", "1 numbers, sum of squares 36", "app: tally exited 0")
    out = con.run(f"appendhex {APP}.wasm 00050474657374", timeout=60)
    assert "appendhex:" not in out and "writehex:" not in out, out[-300:]
    _app(con, "6", "app: tally refused: module hash does not match its manifest")
    con.assert_not_transcript(r"watchdog (reset|expired|bite)", "a guest tripped the watchdog")
