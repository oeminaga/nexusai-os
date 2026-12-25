"""test-wasm-app: the Wasm app sandbox end to end (2026-11-04).

Spec: docs/superpowers/specs/2026-11-04-wasm-rust-apps-design.md.  The
example app (examples/nxapps/hello, built by `make app-build`) is staged over
the console onto a persistent virtio disk, then driven through every outcome
the runtime reports: exit codes, a guest trap, the wall-clock limit, Ctrl-C
(both mid-compute and while blocked on stdin), guest OOM against the 64 MiB
linear-memory cap, a non-Wasm file, and a module whose import the sandbox
does not link.  After each failure the console must still answer -- a guest
can end itself, never the kernel.  Unsigned apps get no capabilities, so the
file write is refused with ENOTCAPABLE.

Boot 2 (same disk) proves signed grants (UCF SBX-001): boot 1 stages a
throwaway sandbox trust anchor (generated per run; no key is ever committed)
and an NSMF manifest granting hello FsRead+FsWrite.  On boot 2 the ops bundle
sets the anchor, the app store installs the manifest once, and hello may
write under /sandbox/hello/ -- twice, so the second run does not trip the
manifest replay guard.  A manifest signed by another key is refused (fail
closed, never downgraded to "no capabilities"), and so is a module whose
bytes changed after signing.
"""
import os
import re
import subprocess
import sys
import tempfile
import time

from harness import PROMPT, QemuConsole, qemu_virt_argv
from stage_file import stage

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

# Minimal module with an empty exported `_start` (type ()->(), no imports).
MINIMAL_START_WASM = bytes.fromhex(
    "0061736d01000000"            # magic + version 1
    "010401600000"                # type section: 1 type, func () -> ()
    "03020100"                    # function section: 1 func of type 0
    "070a01065f73746172740000"    # export section: "_start" -> func 0
    "0a040102000b"                # code section: 1 body, no locals, end
)

# Minimal module: type ()->(), one import `env.foo` of that type, nothing else.
FOREIGN_IMPORT_WASM = bytes.fromhex(
    "0061736d01000000"            # magic + version 1
    "010401600000"                # type section: 1 type, func () -> ()
    "020b0103656e7603666f6f0000"  # import section: env.foo, func type 0
)


def _alive(con):
    out = con.run("pwd", timeout=60)
    assert "/" in out, f"console not answering after a guest failure: {out[-300:]}"


def run(kernel, log, cpu_args):
    wasm_path = os.environ.get("NEXUSAI_TEST_WASM") or os.path.join(REPO, "target", "nxapps", "hello.wasm")
    with open(wasm_path, "rb") as fh:
        hello = fh.read()
    assert hello[:4] == b"\0asm", f"{wasm_path} is not a Wasm module"

    state = os.path.join(REPO, ".state")
    os.makedirs(state, exist_ok=True)
    disk = os.path.join(state, "wasm-app-test.img")
    with open(disk, "wb") as fh:
        fh.truncate(128 * 1024 * 1024)
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ])
    with tempfile.TemporaryDirectory(prefix="wasm-app-keys-") as keys:
        signed = _sign_fixtures(keys, hello)
        with QemuConsole(argv, log) as con:
            con.boot(timeout=300)
            _boot1_unsigned(con, hello)
            _boot1_audit(con)
            _boot1_stage_signed(con, signed)
        with QemuConsole(argv, log + ".boot2") as con:
            con.boot(timeout=300)
            _boot2_signed(con)


def _tool(*args):
    r = subprocess.run([sys.executable, os.path.join(REPO, "tools", "sign_sandbox_manifest.py"), *args],
                       capture_output=True, text=True)
    assert r.returncode == 0, r.stderr
    return r


def _sign_fixtures(keys, hello):
    """Throwaway trust anchor + manifests: hello (id 40, fs-read,fs-write)
    and badsig (id 41) signed by a second, untrusted key."""
    k = lambda n: os.path.join(keys, n)
    _tool("keygen", "--priv-out", k("a.priv"), "--pub-out", k("a.pub"))
    _tool("keygen", "--priv-out", k("b.priv"), "--pub-out", k("b.pub"))
    r = subprocess.run([sys.executable, os.path.join(REPO, "tools", "sign_ota_manifest.py"),
                        "keygen", "--algorithm", "ml-dsa-65", "--out", k("pq.pem")],
                       capture_output=True, text=True)
    assert r.returncode == 0, r.stderr
    with open(k("hello.wasm"), "wb") as fh:
        fh.write(hello)
    with open(k("badsig.wasm"), "wb") as fh:
        fh.write(MINIMAL_START_WASM)
    _tool("sign", "--priv", k("a.priv"), "--mldsa-key", k("pq.pem"),
          "--script-id", "40", "--version", "1", "--caps", "fs-read,fs-write",
          "--module", k("hello.wasm"), "--out", k("hello.nsmf"))
    _tool("sign", "--priv", k("b.priv"), "--mldsa-key", k("pq.pem"),
          "--script-id", "41", "--version", "1", "--caps", "fs-write",
          "--module", k("badsig.wasm"), "--out", k("badsig.nsmf"))
    read = lambda n: open(k(n), "rb").read()
    return {"pub": read("a.pub"), "pq_pub": read("pq.pub"),
            "hello.nsmf": read("hello.nsmf"), "badsig.nsmf": read("badsig.nsmf")}


def _boot1_audit(con):
    """Every boot-1 run wrote APP_RUN start/end rows and both chains verify.
    Staging is ~1,000 audited `writehex` commands in a burst: before the
    2026-11-04 pressure drain (audit::flush_if_pressured) that overflowed the
    persist queue of that time, dropped rows and broke the persisted chain."""
    out = con.run("audit verify", timeout=120)
    assert "audit: in-memory chain OK" in out, out[-500:]
    assert "audit: persisted chain OK" in out, f"persisted audit chain broke under the staging burst: {out[-500:]}"
    out = con.run("log stats", timeout=60)
    assert re.search(r"audit-chain persist drops=0\b", out), f"audit rows dropped from the persisted trail: {out[-500:]}"


def _boot1_stage_signed(con, signed):
    out = con.run("fs acl set rw /nexusai-ops", timeout=60)
    assert "fs acl: set" in out, out[-300:]
    con.run("mkdir /nexusai-ops", timeout=30)
    con.run("mkdir /nexusai-ops/keys", timeout=30)
    stage(con, "/nexusai-ops/keys/sandbox.pub.raw", signed["pub"])
    stage(con, "/nexusai-ops/keys/sandbox_mldsa65.pub", signed["pq_pub"])
    stage(con, "/opt/nxapps/hello.nsmf", signed["hello.nsmf"])
    stage(con, "/opt/nxapps/badsig.wasm", MINIMAL_START_WASM)
    stage(con, "/opt/nxapps/badsig.nsmf", signed["badsig.nsmf"])


def _boot2_signed(con):
    out = con.run("app list", timeout=60)
    assert re.search(r"hello\s+\d+ B\s+sha256:[0-9a-f]{8}\s+signed", out), out[-500:]
    for attempt in ("first", "second"):
        out = con.run("app run hello --write", timeout=180)
        assert "write ok" in out, f"{attempt} signed write failed: {out[-500:]}"
        assert "app: hello exited 0" in out, out[-500:]
        if attempt == "first":
            out = con.run("app list", timeout=60)
            assert re.search(r"hello\s+\d+ B\s+sha256:[0-9a-f]{8}\s+signed caps=0xc", out), out[-500:]
    out = con.run("cat /sandbox/hello/out.txt", timeout=60)
    assert re.search(r"(?m)^ok\s*$", out), out[-300:]
    # Final review I2: a write into a missing directory fails at open, not
    # silently at close; two handles on one file share one buffer.
    out = con.run("app run hello --subwrite", timeout=180)
    assert "subwrite err:" in out, out[-500:]
    out = con.run("app run hello --twofd", timeout=180)
    assert "twofd: ab" in out, out[-500:]
    # Final review I1: renaming the preopen root would orphan it.
    out = con.run("app run hello --renroot", timeout=180)
    assert "rename err:" in out, out[-500:]
    out = con.run("cat /sandbox/hello/out.txt", timeout=60)
    assert re.search(r"(?m)^ok\s*$", out), f"app dir lost after rename attempt: {out[-300:]}"
    out = con.run("app run badsig", timeout=60)
    assert "app: badsig refused:" in out, f"wrongly-signed manifest must refuse the run: {out[-500:]}"
    # Tamper: append a valid custom section, so the module still loads but
    # its bytes (and SHA-256) no longer match what was signed.
    out = con.run("appendhex /opt/nxapps/hello.wasm 00050474657374", timeout=60)
    assert "appendhex:" not in out and "writehex:" not in out, out[-300:]
    out = con.run("app run hello", timeout=60)
    assert "app: hello refused: module hash does not match its manifest (re-sign with make app-sign)" in out, out[-500:]
    # Removing the manifest makes hello unsigned again: it runs, but its write
    # is denied -- in this quiet boot, so the deny event is not lost to the
    # event-queue overflow that boot 1's ~1,000-command staging burst causes.
    con.run("rm /opt/nxapps/hello.nsmf", timeout=60)
    out = con.run("app run hello --write", timeout=180)
    assert "write err:" in out and "app: hello exited 0" in out, out[-500:]
    # Audit (UCF SBX-001 / LOG-001): one structured event per run carrying the
    # full module SHA-256 and the outcome, and one capability-deny event.
    # Second boot over the same disk: the chain continues from boot 1's seed.
    # Before 2026-11-04 the RNG health row logged ahead of init_persist linked
    # to a zero genesis, so this reported BROKEN at index 0 + MISMATCH.
    out = con.run("audit verify", timeout=120)
    assert "audit: in-memory chain OK" in out and "audit: persisted chain OK" in out, f"second-boot audit chain: {out[-500:]}"
    out = con.run("log show event 400", timeout=120)
    assert re.search(r"actor=app:hello action=run target=[0-9a-f]{64} outcome=success reason=exited:0/id:40/caps:c/", out), out[-1500:]
    assert re.search(r"actor=app:badsig action=run target=[0-9a-f]{64} outcome=denied reason=refused:", out), out[-1500:]
    assert re.search(r"actor=app action=capability-deny target=hello outcome=denied reason=path_open", out), out[-1500:]
    con.assert_not_transcript(r"watchdog (reset|expired|bite)", "a guest tripped the watchdog")


def _boot1_unsigned(con, hello):
    stage(con, "/opt/nxapps/hello.wasm", hello)

    out = con.run("app run hello a b", timeout=180)
    assert "hello from wasm args=a b" in out, out[-500:]
    assert re.search(r"rand=\d+ t=\d+", out), out[-500:]
    assert "app: hello exited 0" in out, out[-500:]

    out = con.run("app run hello --exit 7", timeout=180)
    assert "app: hello exited 7" in out, out[-500:]

    out = con.run("app run hello --trap", timeout=180)
    assert "app: hello trapped:" in out, out[-500:]
    _alive(con)

    out = con.run("app run --time 3 hello --loop", timeout=180)
    assert "app: hello timed out after 3 s" in out, out[-500:]
    _alive(con)

    con.send_line("app run hello --loop")
    con.expect(re.escape("app run hello --loop") + r"\n", 60)
    time.sleep(3)
    con.send_raw(b"\x03")
    con.expect(r"app: hello interrupted", 60)
    con.expect(PROMPT, 60)

    con.send_line("app run hello --echo")
    con.expect(re.escape("app run hello --echo") + r"\n", 60)
    time.sleep(3)
    con.send_raw(b"\x03")
    con.expect(r"app: hello interrupted", 60)
    con.expect(PROMPT, 60)

    con.send_line("app run hello --echo")
    con.expect(re.escape("app run hello --echo") + r"\n", 60)
    time.sleep(2)
    con.send_line("hi")
    con.expect(r"echo: hi", 60)
    con.expect(r"app: hello exited 0", 60)
    con.expect(PROMPT, 60)

    out = con.run("app run hello --oom", timeout=300)
    assert "app: hello trapped:" in out, out[-500:]
    _alive(con)

    out = con.run("app run hello --write", timeout=180)
    assert "write err:" in out, f"unsigned app must not write: {out[-500:]}"

    # Final review C1: a 1024 x 48 MiB iovec table is a short write, not a
    # 48 GiB kernel allocation (which OOM-panicked the kernel).
    out = con.run("app run hello --bigiov", timeout=300)
    assert re.search(r"bigiov nwritten=16384", out), out[-500:]
    assert "app: hello exited 0" in out, out[-500:]
    # ... and a flood of cheap fd_write calls inside one fuel slice still
    # honours Ctrl-C (host calls check it, not only slice boundaries).
    con.send_line("app run hello --flood")
    con.expect(re.escape("app run hello --flood") + r"\n", 60)
    time.sleep(2)
    con.send_raw(b"\x03")
    con.expect(r"app: hello interrupted", 120)
    con.expect(PROMPT, 60)
    _alive(con)
    # Final review I4: lines typed while the app computes are kept.
    con.send_line("app run hello --typeahead")
    con.expect(re.escape("app run hello --typeahead") + r"\n", 60)
    con.send_line("first")
    con.send_line("second")
    con.expect(r"echo: first", 180)
    con.expect(r"echo: second", 60)
    con.expect(r"app: hello exited 0", 60)
    con.expect(PROMPT, 60)

    stage(con, "/opt/nxapps/bad.wasm", b"not wasm")
    out = con.run("app run bad", timeout=60)
    assert "app: bad load failed:" in out, out[-500:]
    stage(con, "/opt/nxapps/foreign.wasm", FOREIGN_IMPORT_WASM)
    out = con.run("app run foreign", timeout=60)
    assert "app: foreign load failed: unlinked import" in out, out[-500:]

    out = con.run("app run Bad/Name", timeout=60)
    assert "app: invalid name" in out, out[-500:]
    out = con.run("app run nope", timeout=60)
    assert "app: unknown app nope" in out, out[-500:]

    out = con.run("app list", timeout=60)
    assert re.search(r"hello\s+\d+ B\s+sha256:[0-9a-f]{8}\s+unsigned", out), out[-500:]
    out = con.run("app info hello", timeout=60)
    assert re.search(r"fd_write\s+implemented", out), out[-800:]
    con.assert_not_transcript(r"watchdog (reset|expired|bite)", "a guest tripped the watchdog")
