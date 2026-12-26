"""test-cert-sync: the board's online check-in against the REAL certsvc dev stack.

LOCAL ONLY (needs Docker; `make test-cert-sync` skips without it, and it is
not part of test-qemu-ci).  The Make target brings up Compose project
`certsvc-e2e`, runs `tools/cert_e2e/bootstrap.py` (ceremony, tenant, board
enrolment with a host-made P-256 device key, workstations ws1/ws2 RSA-3072 +
ws3 P-256, recovery P-256, all issued by certsvc from host CSRs and approved
two-person) and builds the kernel with the `kernel.env` that run wrote:
root keys, tenant/group, board serial, check-in host 10.0.2.2:58453 + leaf
pin, and the enrolled device identity.  Nothing here is pre-baked: every
bundle the board sees is built and signed by the certsvc scheduler, the
hostile ones are real certsvc bundles (another tenant's, an older one, one
signature byte flipped), and the USB recipients are the certificates certsvc
issued.

Boot 1, in order (each step names what it proves):
  1  boot: sync host registered + pinned, the first scheduled check-in after
     DHCP installs seq N from the service (status note, `cert status`, one
     `sync-installed:N` row; server: one `first_seen` board_checkin row)
  2  `cert sync` again -> up to date (204), no install row, no new server row
  3  ws1 revoked on the server -> `cert sync` installs N+1 without ws1
  4  board identity renewed on the server -> `cert sync` installs N+2 and
     adopts it; the NEXT check-in authenticates with the renewed certificate:
     the server's `first_checkin_at` of the successor is unset before it and
     set after it (the retired predecessor stays usable during the hand-off,
     so a 204 alone cannot tell them apart — Task 4 review I-2)
  5  certsvc stopped; stand-ins on the board port:
     a  unpinned TLS identity -> handshake refused before any client
        certificate is sent (server-pin-mismatch logged; OBSERVED on both
        sides: the stand-in's message callback saw no non-empty client
        Certificate message, and the guest's `client-cert-sent` rows did not
        grow — harness review I3)
     b  other tenant's bundle -> refused (wrong-tenant)
     c  older bundle -> refused (rollback)
     d  Ed25519 bundle signature byte flipped -> refused (bundle-sig);
        ML-DSA-65 bundle signature byte flipped -> refused (bundle-sig);
        root ML-DSA-65 signature over the signer flipped -> refused
        (signer-sig) — each file otherwise valid (selfcheck.py; review I4)
     e  oversize response -> failed (too-large)
     f  stalled service + Ctrl-C -> failed (cancelled), console back promptly
     g  black hole (TCP only) + Ctrl-C in the handshake -> `cancelled` within
        a few seconds (the handshake loop honours the abort, fix round 2 m-2)
     stored bundle N+2 intact after each
  6  board deactivated -> 403 refused, bundle kept; reactivated -> installed
  6b kiosk: a foreground NXUI app (`python` + `ui.load` + `app.run()`) holds
     core 0, so the main loop never runs; the due scheduled retry runs from
     the app's idle doze once input has been idle 60 s and installs a new
     seq (full ML-DSA-65 verify at that depth), `cert status` records the
     gui-idle site and the measured stack peak (review N-1); the site's
     headroom held twice the boot's deepest measured peak and the floor
  6c live content: a monitor NXUI app (a `vital` widget) holds core 0 while
     a retry is due and nobody touches it for 150 s: no check-in starts
     (fix round 3, review I-A); after the app exits the held retry runs at
     the prompt with the reason `live-medical`, bundle seq unchanged
  7  board certificate revoked -> once the server's board listener refuses
     the certificate in the TLS handshake (host-side probe; an HTTP 403 is
     the contract while its 2 s trust cache catches up), the board's
     check-in fails in the handshake (`tls-handshake` exactly), bundle kept.
     The probe accepts only a TLS-level refusal (rc 35/56 with a TLS
     alert in its error), never a dead or restarting listener (fix round 3,
     review m-H; board side tightened in the final wave, fix3 m-8)
  8  server down -> a half-typed console line holds the due retry (Ctrl-U
     releases it), scheduled retries ~120 s apart after the first (next
     240 s), `sync-failed:tcp-connect` audited ONCE across both attempts
  8b a black hole holds the third scheduled retry until its 10 s handshake
     deadline; a command typed meanwhile is kept (one UART notice) and runs
     afterwards
  9  portal-downloaded `<tenant>-<seq>.nxcb` staged over the console ->
     offline `cert load` installs it
  10 SSH (non-local console) `cert sync` -> refused (local-console-only)
  11 USB certificate-mode export (in-kernel MSC loopback); the NX-0001 and
     INDEX objects decrypt on the host with OpenSSL 3 using the ws2, ws3 and
     recovery private keys; the revoked ws1 key is refused
  12 audit chain verifies
Boot 2 (same disk): the offline-loaded bundle and the renewed identity come
back from storage (before the listeners), `identity-renewed` audited once in
the whole run; `format fs CONFIRM`.  Boot 3: the provisioned identity again.

Typed input is never lost to a background check-in (fix round 2, review
I-1): `crun` types every command once and requires its echo; a check-in that
starts meanwhile keeps the bytes and the console replays them.

Deliberately NOT asserted here (see the Task 4 / fix round 2 reports): the
6 h period and the 240 s step (only their scheduled values are read), the
1 h deferral cap and its audit row, the 60 s GUI idleness boundary, the
safety-display gate (no `safety-link` in this build), the other live-content
kinds (video, recording, USB-share window, `_gui.do_not_interrupt`: host
test `live_content_is_never_interrupted` only), the 75 % stack latch, a
Ctrl-C reaching the app during a GUI-site run, a scheduled repeat 204
(6 h away), "no state write" on a 204 (no FS write counter is observable from
the console; host test `sync_204_changes_nothing`), the state-before-bundle
write order, and a black-holed TCP CONNECT (host-tested shape only).
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
E2E = REPO / "tools" / "cert_e2e"
sys.path.insert(0, str(REPO / "tools"))
sys.path.insert(0, str(REPO / "tools" / "qemu_harness"))

from cms_check import openssl3  # noqa: E402
from harness import PROMPT, HarnessTimeout, QemuConsole, free_tcp_port, qemu_virt_argv  # noqa: E402
from scenarios.usb_msc import _root as msc_root  # noqa: E402
from stage_file import stage  # noqa: E402
from user_helpers import secret_from  # noqa: E402

# Same rule as tools/cert_e2e/common.resolve_out: an EMPTY CERT_E2E_DIR is unset.
OUT = Path(os.environ.get("CERT_E2E_DIR") or REPO / ".state" / "cert-e2e").resolve()
PY = sys.executable
ADMIN_PW = "Adm1nPassw0rd!"
NURSE_PW = "Nurs3Passw0rd!"
SLOW = 300
SYNC_T = 180
STEPS: list[str] = []
_MARK = [0]


def step(text: str) -> None:
    STEPS.append(text)
    print(f"cert-sync: PROVEN {text}", flush=True)


# ---------------------------------------------------------------- host side

def host(script: str, *args: str, timeout: float = 600) -> str:
    result = subprocess.run([PY, str(E2E / script), *args], cwd=E2E, text=True,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=timeout)
    tail = "\n".join(result.stdout.strip().splitlines()[-3:])
    print(f"  $ {script} {' '.join(args)} -> {result.returncode}: {tail}", flush=True)
    assert result.returncode == 0, f"{script} {' '.join(args)} failed:\n{result.stdout[-2000:]}"
    return result.stdout


def seq_of(output: str) -> int:
    for line in reversed(output.strip().splitlines()):
        parts = line.split()
        if parts and parts[0] == "seq" and len(parts) == 2:
            return int(parts[1])
        if line.strip().isdigit():
            return int(line.strip())
    raise AssertionError(f"no `seq <n>` in: {output[-400:]}")


class Standin:
    """One hostile_server.py process on the board port (certsvc stopped)."""

    def __init__(self, *args: str) -> None:
        self.proc = subprocess.Popen([PY, str(E2E / "hostile_server.py"), *args], cwd=E2E, text=True,
                                     stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        line = self.proc.stdout.readline()
        assert "hostile: listening" in line, f"stand-in did not start: {line!r}"
        self.lines: list[str] = []

    def read_line(self, timeout: float = 30) -> str:
        import select
        ready, _, _ = select.select([self.proc.stdout], [], [], timeout)
        if not ready:
            return ""
        line = self.proc.stdout.readline().strip()
        self.lines.append(line)
        return line

    def close(self) -> None:
        if self.proc.poll() is None:
            self.proc.kill()
        self.proc.wait(timeout=10)


def checkin_outcomes() -> list[str]:
    """Server-side evidence: the tenant's board_checkin audit outcomes."""
    sys.path.insert(0, str(E2E))
    import selfcheck  # tools/cert_e2e/selfcheck.py (import has no side effects)
    state = json.loads((OUT / "state.json").read_text())
    return selfcheck.checkin_outcomes(state["tenant"])


# --------------------------------------------------------------- guest side

def power_off(con) -> None:
    """End a boot with the guest IDLE (2026-11-26, final-fix review item 13).

    `QemuConsole.close` sends SIGTERM, which can land inside an EFS2 log-wrap
    checkpoint while the idle-gated log/audit flushers write — a cut there
    used to mount empty or partial, or format, on the next boot.  The
    kernel's `shutdown` verb powers off from the main loop (`power::poll`),
    i.e. between filesystem operations, never inside one; once it printed
    the power-off line the guest only spins, so the fallback terminate is
    safe as well."""
    con.send_line("shutdown")
    con.expect(re.escape("shutdown") + r"\n", 60)
    con.expect(r"nexusai: system power off now", 120)
    try:
        con.wait_exit(30)
    except HarnessTimeout:
        print("  (PSCI SYSTEM_OFF did not exit QEMU; the guest is parked, terminating)",
              flush=True)


def assert_volume_mounted(con, boot: str) -> None:
    """The persisted volume mounted (N-2, 2026-11-26): a mount failure now
    prints one unconditional line and `fs` names it."""
    con.assert_not_transcript(r"nexusai: fs: MOUNT FAILED",
                              f"{boot}: the existing volume failed to mount and was formatted")
    con.assert_not_transcript(r"nexusai: fs: last log-wrap checkpoint did not finish",
                              f"{boot}: the previous boot was cut inside a checkpoint")
    out = crun(con, "fs", timeout=60)
    expect_in(out, "FS mount=mounted", f"{boot} fs mount outcome")


def crun(con, line: str, timeout: float = 120, expect: str | None = None) -> str:
    """`con.run` with one attempt.  A SCHEDULED check-in may start between two
    commands; since fix round 2 (review I-1) it keeps every typed byte and
    the console replays them when it ends (<= ~15 s), so the echo MUST come
    back — a lost line fails the run instead of being retyped."""
    mark = len(con.transcript())
    con.send_line(line)
    try:
        con.expect(re.escape(line) + r"\n", 60)
    except HarnessTimeout:
        seen = con.transcript()[mark:]
        raise AssertionError(f"typed input lost: {line!r} never echoed "
                             f"(background check-in: {'background check-in running' in seen}): "
                             f"{seen[-1500:]}")
    start = con._cursor
    if expect is not None:
        con.expect(expect, timeout)
    con.expect(PROMPT, timeout)
    return con.transcript()[start:con._cursor]


def until_mark(con, *lines: str, timeout: float = 120) -> str:
    """Several commands, output read up to a unique sentinel (the audit log
    contains prompt strings, so `run` would stop early)."""
    _MARK[0] += 1
    mark = f"SYNCEND{_MARK[0]:04d}x{os.getpid()}"
    start = len(con.transcript())
    for line in lines:
        con.send_line(line)
    con.send_line(f"echo {mark}")
    con.expect(rf"(?m)^{mark}\s*$", timeout)
    con.expect(PROMPT, 60)
    return con.transcript()[start:]


AUDIT_SEEN: set[str] = set()


def audit_text(con) -> str:
    """Every structured audit row seen so far in this run (both boots).
    `log show event` only prints the last 4 KiB (and force-drains the
    deferred queue), and the TLS client writes ~20 rows per check-in, so the
    whole current and previous (rotated) file is read with `tail`; rows are
    kept by their full text (each carries its own chain `mac=`), so counts
    are exact as long as this runs before a row rotates out of audit.log.1
    (it runs after every step)."""
    text = until_mark(con, "log show event 1", "tail -n 5000 /var/log/audit.log.1",
                      "tail -n 5000 /var/log/audit.log", timeout=180)
    for line in text.splitlines():
        m = re.search(r"audit tick=\d+ (seq=\d+ .* mac=[0-9a-f]+)\s*$", line)
        if m:
            AUDIT_SEEN.add(m.group(1))
    return "\n".join(sorted(AUDIT_SEEN))


def rows(text: str, label: str) -> int:
    return len(re.findall(rf"(?<![\w:-]){re.escape(label)}(?![\w:-])", text))


def status(con) -> str:
    return crun(con, "cert status", timeout=60)


def status_seq(con) -> int:
    out = status(con)
    m = re.search(r"(?m)^cert: bundle seq (\d+), tenant ", out)
    assert m, f"cert status has no bundle line: {out[-1200:]}"
    return int(m.group(1))


def sync(con) -> str:
    return crun(con, "cert sync", timeout=SYNC_T, expect=r"cert: (sync|refused)")


def expect_in(out: str, text: str, what: str) -> None:
    assert text in out, f"{what}: expected {text!r} in:\n{out[-1500:]}"


def sync_installs(con, seq: int, recipients: int, what: str) -> str:
    """`cert sync` must leave `seq` active.  A scheduled retry may have
    installed it moments earlier (then this sync is the 204 after it) — the
    background status note must show that install."""
    before = len(con.transcript())
    out = sync(con)
    if f"cert: sync installed bundle seq {seq} ({recipients} recipients)" not in out:
        expect_in(out, "cert: sync up to date", what)
        expect_in(con.transcript()[max(0, before - 20000):],
                  f"cert: sync installed bundle seq {seq} ({recipients} recipients)", what)
    assert status_seq(con) == seq, f"{what}: active seq is not {seq}"
    return out


def recipients_in_status(con) -> set[str]:
    return set(re.findall(r"(?m)^cert: recipient (\S+) ", status(con)))


def wire(state: dict, name: str) -> str:
    return state["certs"][name]["wire_name"]


# ------------------------------------------------------------------ USB part

def usb_export_and_decrypt(con, state: dict, work: Path) -> None:
    out = crun(con, f"user add admin1 admin {ADMIN_PW}", timeout=SLOW)
    admin = secret_from(out)
    expect_in(crun(con, f"user confirm admin1 {ADMIN_PW} {admin.fresh()}", timeout=SLOW),
              "user: admin1 active", "confirm admin")
    out = crun(con, f"user add nurse1 clinician {NURSE_PW} --by admin1 {ADMIN_PW} {admin.fresh()}",
               timeout=SLOW)
    nurse = secret_from(out)
    expect_in(crun(con, f"user confirm nurse1 {NURSE_PW} {nurse.fresh()}", timeout=SLOW),
              "user: nurse1 active", "confirm nurse")
    out = crun(con, f"usb export mode cert --by admin1 {ADMIN_PW} {admin.fresh()}", timeout=SLOW)
    expect_in(out, "usb: export mode cert", "cert mode")
    plain = b"NexusAI cert-sync e2e recording\x00" + bytes(range(256)) + b"\xff end\n"
    expect_in(crun(con, "rec create scan1", timeout=60), "rec: created", "rec create")
    stage(con, "/rec/scan1", plain, timeout=60)
    out = crun(con, f"rec export scan1 --by nurse1 {NURSE_PW} {nurse.fresh()}", timeout=SLOW)
    expect_in(out, f"rec: exported scan1 sha256 {hashlib.sha256(plain).hexdigest()}", "rec export")
    expect_in(crun(con, f"usb share enable --by admin1 {ADMIN_PW} {admin.fresh()}", timeout=SLOW),
              "usb: sharing enabled", "enable sharing")
    expect_in(crun(con, "usb share selftest attach", timeout=SLOW), "usb-selftest: attach automatic",
              "cert-mode MSC attach is automatic")
    expect_in(crun(con, "usb share status", timeout=60), "usb: session auto(cert) cert", "auto(cert) session")
    out = crun(con, "usb share selftest msc", timeout=SLOW)
    expect_in(out, "msc-selftest: tree ok", "MSC tree")
    names, _ = msc_root(out)
    assert set(names) == {"NX-0001.p7m", "INDEX.p7m"}, f"neutral objects: {names}"
    assert "scan1" not in out and "nurse1" not in out, "clear-text name on the PC-facing volume"
    dump = work / "usb"
    dump.mkdir(parents=True, exist_ok=True)
    for name in names:
        m = re.search(rf"msc-selftest: hex {re.escape(name)} ([0-9a-f]+)", out)
        assert m, f"no loopback dump of {name}"
        (dump / name).write_bytes(bytes.fromhex(m.group(1)))
    openssl, version = openssl3()
    assert version.startswith("OpenSSL 3."), version
    rdir = OUT / "recipients"

    def decrypt(obj: str, who: str) -> subprocess.CompletedProcess:
        target = dump / f"{obj}.{who}.plain"
        result = subprocess.run(
            [openssl, "cms", "-decrypt", "-binary", "-inform", "DER", "-in", str(dump / obj),
             "-recip", str(rdir / f"{who}.crt.pem"), "-inkey", str(rdir / f"{who}.key.pem"),
             "-out", str(target)], capture_output=True, text=True, check=False)
        if result.returncode != 0:
            target.unlink(missing_ok=True)
        return result

    index_plain = None
    for who in ("ws2", "ws3", "recovery"):
        r = decrypt("NX-0001.p7m", who)
        assert r.returncode == 0, f"NX-0001.p7m / {who}: {r.stderr}"
        assert (dump / f"NX-0001.p7m.{who}.plain").read_bytes() == plain, f"{who}: plaintext differs"
        r = decrypt("INDEX.p7m", who)
        assert r.returncode == 0, f"INDEX.p7m / {who}: {r.stderr}"
        text = (dump / f"INDEX.p7m.{who}.plain").read_bytes()
        assert b"NX-0001.p7m,scan1," in text and hashlib.sha256(plain).hexdigest().encode() in text, text
        assert index_plain in (None, text), "INDEX plaintext differs between recipients"
        index_plain = text
        print(f"cert-sync: decrypt NX-0001.p7m + INDEX.p7m with {who}: OK ({version})", flush=True)
    # Review m-5: the refusal must be a CMS decryption refusal with a VALID
    # ws1 key pair — not a missing file, a broken key or an argument error.
    # (OpenSSL 3 reports a non-recipient as "Error decrypting CMS using
    # private key" when -recip is given; older wording: "no matching
    # recipient".)
    def pub(*argv: str) -> str:
        return subprocess.run([openssl, *argv], capture_output=True, text=True, check=True).stdout
    assert pub("pkey", "-in", str(rdir / "ws1.key.pem"), "-pubout") == \
        pub("x509", "-in", str(rdir / "ws1.crt.pem"), "-noout", "-pubkey"), "ws1 key does not match its cert"
    for obj in ("NX-0001.p7m", "INDEX.p7m"):
        r = decrypt(obj, "ws1")
        assert r.returncode != 0, f"revoked ws1 key decrypted {obj}"
        assert re.search(r"(?i)no matching recipient|error decrypting cms", r.stderr), \
            f"ws1 / {obj}: {r.stderr[-600:]}"
    for path in dump.glob("*.plain"):
        path.unlink()


# --------------------------------------------------------------- kiosk part

STACK_RE = re.compile(r"cert: last scheduled check-in at (\S+): stack peak (\d+) KiB of (\d+) KiB "
                      r"headroom \(max peak (\d+) KiB, gui-idle needs (\d+) KiB\)")
# cert_sync_policy::GUI_STACK_FLOOR_BYTES / 1024 (fix round 3, review I-B).
GUI_STACK_FLOOR_KIB = 1536


def stack_sample(out: str, site: str) -> tuple[int, int, int, int]:
    """(peak, headroom, max peak, need) of the last scheduled run, KiB; the
    run must be at `site`, need = max(floor, 2 x max peak), and no run may
    have latched the GUI site off."""
    m = STACK_RE.search(out)
    assert m and m.group(1) == site, f"no {site} stack sample: {out[-1000:]}"
    peak, room, top, need = (int(m.group(i)) for i in range(2, 6))
    assert 0 < peak <= top, f"stack peak {peak} KiB, max {top} KiB"
    assert abs(need - max(GUI_STACK_FLOOR_KIB, 2 * top)) <= 1, f"need {need} KiB for max peak {top} KiB"
    assert "gui-idle check-ins off" not in out, "a run latched the GUI site off"
    assert peak * 4 <= room * 3, f"peak {peak} KiB past 75 % of {room} KiB"
    return peak, room, top, need

KIOSK = [
    "import ui",
    "app = ui.load('window \"Kiosk\"' + chr(10) + '  label \"cert check-in e2e\"')",
    "print('KIOSK-READY')",
    "try:",
    "    app.run()",
    "except KeyboardInterrupt:",
    "    print('KIOSK-DONE')",
]


def kiosk_check_in(con, seq: int) -> int:
    """Review N-1: while `python` runs an NXUI app the main loop never runs,
    so only the app's idle doze (`nexusai_gui_idle_wait` ->
    `cert_bundle_svc::gui_idle_tick`) can check in.  A new bundle is made
    while the board's schedule is 6 h away, the service is stopped so one
    operator check-in fails (retry due in <= 60 s), the app is started, the
    service comes back, and the retry must run from inside the app — the
    full fetch + ML-DSA-65 verify + install at that stack depth."""
    host("actions.py", "deactivate-board")
    new = seq_of(host("actions.py", "reactivate-board"))
    assert new > seq, f"reactivation made no new bundle ({new} <= {seq})"
    body = ", ".join(repr(line) for line in KIOSK)
    crun(con, f"python -c f=open('/var/kiosk.py','w'); f.write(chr(10).join([{body}])); f.close()",
         timeout=120)
    host("stack.py", "stop-service")
    out = sync(con)
    expect_in(out, "cert: sync failed (tcp-connect)", "service down before the kiosk app")
    mark = len(con.transcript())
    con.send_line("python -c exec(open('/var/kiosk.py').read())")
    con.expect(r"KIOSK-READY", 180)
    t_app = time.monotonic()
    host("stack.py", "service", "full")
    # Due <= 60 s after the failure, then 60 s without input (the launch
    # line was the last); a retry that still finds the service starting
    # comes 120 s later.
    con.expect(rf"cert: sync installed bundle seq {new} \(3 recipients\)", 420)
    took = time.monotonic() - t_app
    seen = con.transcript()[mark:]
    assert "KIOSK-DONE" not in seen and "cert: background check-in running" in seen, seen[-1500:]
    con.send_raw(b"\x03")  # the VM hook's Ctrl-C ends app.run()
    con.expect(r"KIOSK-DONE", 60)
    con.expect(PROMPT, 60)
    out = status(con)
    expect_in(out, f"cert: last sync installed seq {new} at ", "kiosk check-in status")
    peak, room, top, need = stack_sample(out, "gui-idle")
    assert room >= need, f"gui-idle run started with {room} KiB, needs {need} KiB"
    assert rows(audit_text(con), f"sync-installed:{new}") == 1, f"want one sync-installed:{new} row"
    step(f"6b kiosk NXUI app held core 0: the due retry ran from its idle doze {took:.0f}s after the "
         f"app started and installed seq {new}; stack peak {peak} KiB of {room} KiB headroom "
         f"(boot max {top} KiB, the site needs {need} KiB)")
    return new


MONITOR = [
    "import ui",
    "app = ui.load('window \"Monitor\"' + chr(10) + '  vital src=hr' + chr(10) + '  alarm_bar')",
    "print('MONITOR-READY')",
    "try:",
    "    app.run()",
    "except KeyboardInterrupt:",
    "    print('MONITOR-DONE')",
]


def live_content_holds_check_in(con, seq: int) -> None:
    """Fix round 3, review I-A: a watched screen is idle by design.  A
    monitor app (a `vital` widget: medical content) holds core 0 while a
    retry is due and nobody touches it for 150 s -- far past the 60 s input
    idleness that let 6b's kiosk check in.  No check-in may start under it;
    once it exits, the held retry runs at the prompt and names the reason."""
    body = ", ".join(repr(line) for line in MONITOR)
    crun(con, f"python -c f=open('/var/monitor.py','w'); f.write(chr(10).join([{body}])); f.close()",
         timeout=120)
    host("stack.py", "stop-service")
    out = sync(con)
    expect_in(out, "cert: sync failed (tcp-connect)", "service down before the monitor app")
    mark = len(con.transcript())
    con.send_line("python -c exec(open('/var/monitor.py').read())")
    con.expect(r"MONITOR-READY", 180)
    host("stack.py", "service", "full")
    time.sleep(150)
    seen = con.transcript()[mark:]
    assert "MONITOR-DONE" not in seen, seen[-1500:]
    assert "background check-in running" not in seen, \
        f"a scheduled check-in started over live medical content: {seen[-1500:]}"
    con.send_raw(b"\x03")
    con.expect(r"MONITOR-DONE", 60)
    con.expect(PROMPT, 60)
    held = con.expect(r"cert: check-in deferred (\d+)s \(([a-z-]+)\); starting it now", 90)
    assert held.group(2) == "live-medical", f"held by {held.group(2)!r}, want live-medical"
    # Due <= 60 s after the failed sync, so of the 150 s hold at least ~90 s
    # were spent due and held (measured 94 s); 6b's kiosk started after 60 s.
    assert int(held.group(1)) >= 75, f"deferred only {held.group(1)}s"
    con.expect(r"cert: background check-in running", 30)
    time.sleep(5)
    out = status(con)
    expect_in(out, "cert: last sync up to date at ", "held retry after the monitor app")
    assert status_seq(con) == seq
    step(f"6c monitor NXUI app (vital widget) untouched for 150 s with a retry due: no check-in "
         f"under it; after exit the retry ran at the prompt, held {held.group(1)}s by live-medical, "
         f"up to date, seq {seq} kept")


def typed_during_background_check_in(con, env: dict, due_in: int) -> None:
    """Fix round 2, review I-1: a black hole on the board port holds the
    third scheduled retry in its TLS handshake until the 10 s handshake
    deadline (inside the 15 s scheduled budget).
    A command typed right after it starts must NOT be discarded: the
    one-shot UART notice appears (printed whatever `console notices` says),
    and the command runs once the check-in ends."""
    import socket
    import threading
    hole = socket.socket()
    hole.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    hole.bind(("127.0.0.1", int(env["NEXUSAI_CERT_SYNC_PORT"])))
    hole.listen(4)
    held = []
    threading.Thread(target=lambda: held.append(hole.accept()), daemon=True).start()
    marker = f"KEPT{os.getpid()}"
    try:
        mark = len(con.transcript())
        deadline = time.monotonic() + due_in + 60
        while "background check-in running" not in con.transcript()[mark:]:
            assert time.monotonic() < deadline, "no scheduled retry against the black hole"
            time.sleep(0.2)
        t_typed = time.monotonic()
        con.send_line(f"echo {marker}")
        con.expect(r"cert: background check-in running; typed input is kept \(Ctrl-C cancels\)", 30)
        con.expect(rf"(?m)^{marker}\s*$", 60)
        waited = time.monotonic() - t_typed
        con.expect(PROMPT, 30)
    finally:
        for conn, _ in held:
            conn.close()
        hole.close()
    assert held, "the scheduled retry never reached the black hole"
    seen = con.transcript()[mark:]
    assert seen.count("typed input is kept") == 1, "the notice must print exactly once"
    out = status(con)
    expect_in(out, "cert: last sync failed (tls-handshake)", "handshake-deadline-bound scheduled retry")
    assert 5 <= waited <= 16, f"the typed command ran {waited:.1f}s after typing (want ~the 10 s deadline)"
    step(f"8b a command typed during a black-holed scheduled check-in was kept: one notice, the "
         f"command ran {waited:.1f}s later when the 10 s handshake deadline ended the attempt")


def revoked_refused_in_handshake(timeout: float = 30) -> tuple[float, str]:
    """Host-side mTLS probe with the board's current (revoked) certificate:
    returns the seconds until the listener refused it in the TLS handshake,
    and the error.  The rule (403 only while the 2 s trust cache is warm,
    then rc 35/56 WITH a TLS alert; a dead or restarting listener fails)
    lives in selfcheck.revoked_refused_in_handshake, shared with the
    harness's own self-check (harness review M5)."""
    sys.path.insert(0, str(E2E))
    import selfcheck
    try:
        return selfcheck.revoked_refused_in_handshake(OUT / "device" / "device.current.crt.pem",
                                                      timeout)
    except selfcheck.E2EError as error:
        raise AssertionError(str(error)) from error


# ---------------------------------------------------------------------- run

def run(kernel, log, cpu_args):
    disk = Path(os.environ["NEXUSAI_CERT_SYNC_DISK"])
    ssh_key = os.environ["NEXUSAI_TEST_SSH_ADMIN_KEY"]
    kernel = str(kernel)
    migration = os.environ["NEXUSAI_CERT_SYNC_MIGRATION_KERNEL"]
    assert Path(migration).is_file(), f"migration kernel missing: {migration}"
    assert disk.is_file(), f"staged disk missing: {disk}"
    state = json.loads((OUT / "state.json").read_text())
    env = json.loads((OUT / "kernel.json").read_text())
    host_port = f"{env['NEXUSAI_CERT_SYNC_HOST']}:{env['NEXUSAI_CERT_SYNC_PORT']}"
    work = OUT / "scenario"
    work.mkdir(parents=True, exist_ok=True)
    ssh_port = free_tcp_port()
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
        "-device", "virtio-net-pci,netdev=net0",
        "-netdev", f"user,id=net0,hostfwd=tcp:127.0.0.1:{ssh_port}-:22",
    ])
    first = seq_of(host("actions.py", "latest-seq"))
    t0 = time.monotonic()
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        # ---- 1: boot registration + first scheduled check-in
        con.wait_transcript(rf"cert: sync host {re.escape(host_port)} \(pinned\)", 30)
        con.wait_transcript(rf"cert: sync installed bundle seq {first} \(4 recipients\)", 240)
        out = status(con)
        for text in (f"cert: bundle seq {first}, tenant ", "cert: bundle source sync",
                     f"cert: sync host {host_port}", f"cert: last sync installed seq {first} at ",
                     "cert: identity provisioned, valid until ",
                     f"cert: identity renewal for board serial {env['NEXUSAI_CERT_BOARD_SERIAL']}"):
            expect_in(out, text, "boot check-in status")
        m = re.search(r"cert: next sync in (\d+)s", out)
        assert m and 21000 <= int(m.group(1)) <= 21600, f"6 h period after success: {out[-800:]}"
        assert recipients_in_status(con) == {wire(state, n) for n in ("ws1", "ws2", "ws3", "recovery")}
        main_peak, main_room, top, need = stack_sample(out, "main-loop")
        assert top == main_peak, "the first run calibrates the boot maximum"
        print(f"cert-sync: boot check-in (install, ML-DSA-65 verify) at main-loop: stack peak "
              f"{main_peak} KiB of {main_room} KiB; gui-idle needs {need} KiB", flush=True)
        audit = audit_text(con)
        assert rows(audit, f"sync-installed:{first}") == 1, f"want one sync-installed:{first} row"
        assert "client-cert-sent:ecdsa-p256" in audit, "client certificate disclosure not logged"
        assert "server-pin-match" in audit, "pin match not logged"
        server = checkin_outcomes()
        assert server == ["first_seen"], f"server board_checkin rows after boot: {server}"
        step(f"1 boot: sync host pinned, first scheduled check-in installed seq {first} "
             f"(1 audit row, 6 h next, server first_seen, stack peak {main_peak} KiB)")

        # ---- 2: repeat -> 204
        out = sync(con)
        expect_in(out, "cert: sync up to date", "repeat check-in")
        audit = audit_text(con)
        assert rows(audit, f"sync-installed:{first}") == 1 and rows(audit, "sync-up-to-date") == 1
        assert status_seq(con) == first
        assert checkin_outcomes() == ["first_seen"], "a 204 added a server audit row"
        step("2 repeat cert sync: 204 up to date, no install row, no new server row")

        # ---- 3: revoke ws1 -> N+1 without it
        s3 = seq_of(host("actions.py", "revoke-recipient", "ws1"))
        sync_installs(con, s3, 3, "ws1 revocation")
        assert recipients_in_status(con) == {wire(state, n) for n in ("ws2", "ws3", "recovery")}
        step(f"3 ws1 revoked on the server: cert sync installed seq {s3} without ws1")

        # ---- 4: identity renewal
        s4 = seq_of(host("actions.py", "renew-board-identity"))
        mark = len(con.transcript())
        sync_installs(con, s4, 3, "identity renewal")
        expect_in(con.transcript()[mark:], "cert: identity certificate renewed, valid until ",
                  "renewal adopted")
        expect_in(status(con), "cert: identity renewed (bundle), valid until ", "status after renewal")
        # Review I-2: the check-in that FETCHED the renewal authenticated with
        # the predecessor (hand-off), so the successor has not checked in yet.
        renewed = json.loads((OUT / "state.json").read_text())["board_cert"]["serial"]
        expect_in(host("actions.py", "board-cert-checked-in"), f"checked-in {renewed} no",
                  "successor before the next check-in")
        out = sync(con)
        expect_in(out, "cert: sync up to date", "check-in with the renewed certificate")
        expect_in(host("actions.py", "board-cert-checked-in"), f"checked-in {renewed} yes",
                  "the next check-in presented the renewed certificate")
        outcomes = checkin_outcomes()
        assert outcomes[-1] in ("bundle_served", "up_to_date") and "refused" not in outcomes, outcomes
        step(f"4 identity renewed: seq {s4} adopted it; the next check-in presented the renewed "
             f"certificate (server first_checkin_at of {renewed}: unset before, set after)")

        # ---- 5: stand-ins on the board port
        host("hostile_server.py", "make-files", "--rollback-seq", str(s3))
        host("stack.py", "stop-service")
        # 5a: unpinned identity.  Harness review I3: both sides are OBSERVED
        # — the stand-in records every client Certificate handshake message
        # (message callback), and the guest's own `client-cert-sent` audit
        # rows must not grow across the step.
        sent_before = rows(audit_text(con), "client-cert-sent:ecdsa-p256")
        st = Standin("wrong-identity", "--max-connections", "1")
        try:
            out = sync(con)
            seen = st.read_line(30)
        finally:
            st.close()
        assert re.search(r"cert: sync failed \((tls-handshake|closed-no-response)\), stored bundle kept", out), out
        assert re.search(r"client-cert=no \([^)]*\) observed=msg-callback", seen), \
            f"stand-in saw (or could not observe) a client certificate: {seen!r}"
        audit = audit_text(con)
        assert rows(audit, "client-cert-sent:ecdsa-p256") == sent_before, \
            "the board logged a client-certificate disclosure to the unpinned server"
        assert "server-pin-mismatch" in audit, "pin mismatch not logged"
        assert status_seq(con) == s4
        step(f"5a unpinned server: {re.search(r'sync failed [(]([^)]+)', out).group(1)}, "
             f"no client certificate sent ({seen}), server-pin-mismatch logged, seq {s4} kept")
        # 5b-d: valid-identity stand-ins with refused bundles
        # Harness review I4: the ML-DSA-65 bundle signature and the root's
        # signature over the signer certificate are each refused on their own.
        for name, label in (("other-tenant", "wrong-tenant"), ("rollback", "rollback"), ("badsig", "bundle-sig"),
                            ("mldsa-badsig", "bundle-sig"), ("signer-badsig", "signer-sig")):
            st = Standin("serve", "--file", name, "--max-requests", "1")
            try:
                out = sync(con)
                served = st.read_line(30)
            finally:
                st.close()
            assert "hostile: served" in served and "tls=TLSv1.3" in served, served
            expect_in(out, f"cert: sync refused ({label}), stored bundle kept", name)
            assert status_seq(con) == s4, f"{name} changed the stored bundle"
            audit_text(con)
            step(f"5 {name}: served over pinned mTLS, refused ({label}), seq {s4} kept")
        audit = audit_text(con)
        for label, want in (("wrong-tenant", 1), ("rollback", 1), ("bundle-sig", 2), ("signer-sig", 1)):
            assert rows(audit, f"sync-refused:{label}") >= want, f"want {want} sync-refused:{label} row(s)"
        # 5e: oversize
        big = work / "oversize.bin"
        big.write_bytes(os.urandom(524_288 + 32 * 1024))  # over nxcert_bundle MAX_FILE
        st = Standin("serve", "--file", str(big), "--max-requests", "1")
        try:
            out = sync(con)
        finally:
            st.close()
        expect_in(out, "cert: sync failed (too-large), stored bundle kept", "oversize")
        assert status_seq(con) == s4
        step(f"5e oversize response: failed (too-large), seq {s4} kept")
        # 5f: stalled service + Ctrl-C
        st = Standin("stall", "--seconds", "90")
        try:
            con.send_line("cert sync")
            con.expect(r"cert sync\n", 40)
            stalled = st.read_line(60)
            assert "hostile: stalling" in stalled, f"stand-in never got the request: {stalled!r}"
            time.sleep(2)
            t_cancel = time.monotonic()
            con.send_raw(b"\x03")
            con.expect(r"cert: sync failed \(cancelled\), stored bundle kept", 30)
            con.expect(PROMPT, 30)
            cancel_s = time.monotonic() - t_cancel
        finally:
            st.close()
        assert cancel_s < 15, f"Ctrl-C took {cancel_s:.1f}s"
        assert status_seq(con) == s4
        assert rows(audit_text(con), "sync-failed:cancelled") == 1, "want one sync-failed:cancelled row"
        step(f"5f stalled service: Ctrl-C cancelled the check-in in {cancel_s:.1f}s, seq {s4} kept")
        # 5g: black hole (TCP accepted, no TLS answer): Ctrl-C during the
        # HANDSHAKE lands when that phase ends (its own deadline) and is
        # labelled `cancelled`, not `tls-handshake` (Task 3 review m3).
        import socket
        import threading
        hole = socket.socket()
        hole.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        hole.bind(("127.0.0.1", int(env["NEXUSAI_CERT_SYNC_PORT"])))
        hole.listen(4)
        held = []
        threading.Thread(target=lambda: held.append(hole.accept()), daemon=True).start()
        try:
            t_start = time.monotonic()
            con.send_line("cert sync")
            con.expect(r"cert sync\n", 40)
            time.sleep(2)
            con.send_raw(b"\x03")
            con.expect(r"cert: sync failed \(cancelled\), stored bundle kept", 40)
            con.expect(PROMPT, 30)
            hole_s = time.monotonic() - t_start
        finally:
            for conn, _ in held:
                conn.close()
            hole.close()
        assert held, "the black hole never saw the board connect"
        # Ctrl-C at +2 s; the handshake loop honours the abort (fix round 2
        # m-2), so the cancel lands well before the 10 s handshake deadline.
        assert hole_s < 8, f"Ctrl-C in the handshake took {hole_s:.1f}s (deadline-bound?)"
        assert status_seq(con) == s4
        assert rows(audit_text(con), "sync-failed:cancelled") == 2, "want a second sync-failed:cancelled row"
        step(f"5g black-holed handshake: Ctrl-C -> cancelled (not tls-handshake), "
             f"{hole_s:.1f}s from sending the command")

        # ---- 6: deactivate -> 403, reactivate -> install
        host("stack.py", "service", "full")
        host("actions.py", "deactivate-board")
        out = sync(con)
        expect_in(out, "cert: sync refused (server-refused-403), stored bundle kept", "deactivated board")
        assert status_seq(con) == s4
        assert checkin_outcomes()[-1] == "refused", "server did not audit the refusal"
        step(f"6 deactivated board: HTTP 403 refused, seq {s4} kept, server refused row "
             "(also: the HTTPS request after the Ctrl-C was not aborted)")
        s6 = seq_of(host("actions.py", "reactivate-board"))
        sync_installs(con, s6, 3, "reactivated board")
        step(f"6 reactivated board: installed seq {s6}")

        # ---- 6b: kiosk -- a foreground NXUI app holds core 0 (review N-1)
        s6 = kiosk_check_in(con, s6)

        # ---- 6c: live content is never interrupted (fix round 3, I-A)
        live_content_holds_check_in(con, s6)

        # ---- 7: board certificate revoked
        s7 = seq_of(host("actions.py", "revoke-board"))
        download = work / "download"
        download.mkdir(exist_ok=True)
        host("actions.py", "download-bundle", f"{download}/")
        offline = sorted(download.glob(f"*-{s7}.nxcb"))
        assert len(offline) == 1, f"downloaded bundle for seq {s7}: {list(download.iterdir())}"
        # The board listener caches its trust state for 2 s (372d135f): until
        # it refreshes, the HTTP layer answers 403 for the revoked
        # certificate; afterwards the TLS handshake refuses it.  Wait for the
        # TLS-level refusal from the host with the same certificate and key
        # (only those two answers are the contract), then check in once.
        tls_refused, tls_error = revoked_refused_in_handshake()
        out = sync(con)
        # fix3 review m-8: the server contract is a protected
        # certificate_revoked alert in the handshake, so the board side is
        # exactly `tls-handshake` (a dead listener's `closed-no-response`
        # no longer passes).
        m = re.search(r"cert: sync failed \((tls-handshake)\), stored bundle kept", out)
        assert m, f"revoked board: {out[-800:]}"
        assert status_seq(con) == s6
        step(f"7 revoked board certificate: listener refused it in the handshake after {tls_refused:.1f}s "
             f"(host probe: {tls_error}), board check-in failed at the transport ({m.group(1)}), "
             f"seq {s6} kept")

        # ---- 8: server down, scheduled back-off
        host("stack.py", "stop-service")
        # The kiosk step's operator `cert sync` already wrote one (operator
        # runs are audited every time); the scheduled ones below add one.
        tcp_rows = rows(audit_text(con), "sync-failed:tcp-connect")
        out = status(con)
        m = re.search(r"cert: next sync in (\d+)s", out)
        assert m and int(m.group(1)) <= 60, f"retry after a failure must be <= 60 s: {out[-600:]}"
        due_in = int(m.group(1))
        # Review item 7: a half-typed console line holds a due scheduled
        # check-in (cert_sync_policy::Deferral never overrides typing).
        mark = len(con.transcript())
        con.send_raw(b"cert stat")
        time.sleep(due_in + 15)
        assert "background check-in running" not in con.transcript()[mark:], (
            "a scheduled check-in started over a half-typed console line")
        con.send_raw(b"\x15")  # Ctrl-U: the line is gone -> the overdue attempt starts
        deadline = time.monotonic() + 30
        while "background check-in running" not in con.transcript()[mark:]:
            assert time.monotonic() < deadline, "overdue check-in did not start once the line was cleared"
            time.sleep(0.5)
        t_first = time.monotonic()
        step(f"8 a half-typed line deferred the due retry {due_in + 15}s; Ctrl-U -> it started at once")
        time.sleep(3)
        out = status(con)
        expect_in(out, "cert: last sync failed (tcp-connect)", "first scheduled retry")
        m = re.search(r"cert: next sync in (\d+)s", out)
        assert m and 100 <= int(m.group(1)) <= 120, f"second retry ~120 s: {out[-600:]}"
        mark = len(con.transcript())
        deadline = time.monotonic() + 180
        while "background check-in running" not in con.transcript()[mark:]:
            assert time.monotonic() < deadline, "no second scheduled retry"
            time.sleep(1)
        gap = time.monotonic() - t_first
        time.sleep(3)
        out = status(con)
        expect_in(out, "cert: last sync failed (tcp-connect)", "second scheduled retry")
        m = re.search(r"cert: next sync in (\d+)s", out)
        assert m and 220 <= int(m.group(1)) <= 240, f"third retry ~240 s: {out[-600:]}"
        third = int(m.group(1))
        assert 110 <= gap <= 135, f"second retry came {gap:.0f}s after the first (want ~120)"
        audit = audit_text(con)
        assert rows(audit, "sync-failed:tcp-connect") == tcp_rows + 1, (
            f"server-down failure must be audited once, got "
            f"{rows(audit, 'sync-failed:tcp-connect') - tcp_rows}")
        assert status_seq(con) == s6
        step(f"8 server down: scheduled retries {gap:.0f}s apart after the first (~60 s step), "
             f"next in {third}s, sync-failed:tcp-connect audited once, seq {s6} kept")

        # ---- 8b: typing during a scheduled check-in is kept (review I-1)
        typed_during_background_check_in(con, env, third)

        # ---- 9: offline cert load of the portal download
        guest = f"/var/{offline[0].name[-24:]}"
        t_stage = time.monotonic()
        stage(con, guest, offline[0].read_bytes(), timeout=60)
        print(f"cert-sync: staged {offline[0].stat().st_size} B in {time.monotonic() - t_stage:.0f}s", flush=True)
        out = crun(con, f"cert load {guest}", timeout=SYNC_T)
        expect_in(out, f"cert: loaded bundle seq {s7} (3 recipients)", "offline load")
        out = status(con)
        expect_in(out, "cert: bundle source file (cert load)", "offline source")
        step(f"9 portal-downloaded {offline[0].name}: offline cert load installed seq {s7}")

        # ---- 12: audit chain
        out = crun(con, "audit verify", timeout=180)
        expect_in(out, "audit: in-memory chain OK", "in-memory chain")
        expect_in(out, "audit: persisted chain OK", "persisted chain")
        step("12 audit chain verifies (in-memory + persisted)")
        # Review m-4: this build does not arm a hardware watchdog, so "no
        # watchdog line" proved nothing.  What IS observable: the nested
        # pump origins that stamp the progress checkpoint (`fault::
        # note_checkpoint` -> `pet_tick`) ran inside the client waits and
        # the kiosk's GUI doze.  A real watchdog being fed is NOT proven.
        out = crun(con, "svc status", timeout=60)
        for origin in ("client-wait", "gui"):
            m = re.search(rf"svc: origin={origin} runs=(\d+)", out)
            assert m and int(m.group(1)) > 0, f"no {origin} pump runs: {out[-1200:]}"
        con.assert_not_transcript(r"(?i)kernel panic", "panic")
        power_off(con)

    # Steps 10 and 11 need what only a migration build (NEXUSAI_ALLOW_CLASSICAL=1)
    # has: stock OpenSSH cannot log in with ML-DSA, and OpenSSL's CMS recipients
    # are RSA / P-256, which default builds refuse since 2026-12-03.  Same disk,
    # same code paths otherwise; every other step runs on the default kernel.
    with QemuConsole([migration if a == kernel else a for a in argv], log + ".migration") as con:
        con.boot(timeout=300)
        assert_volume_mounted(con, "migration boot")
        con.wait_transcript(r"nexusai: sshd initialized on port 22", 120)
        # ---- 10: SSH origin refused
        rc, sout = ssh_cert_sync(ssh_port, ssh_key)
        assert "cert: refused (local-console-only)" in sout, f"SSH cert sync (rc={rc}): {sout[-800:]}"
        assert status_seq(con) == s7
        step("10 cert sync over SSH: refused (local-console-only) [migration kernel]")

        # ---- 11: USB cert-mode export decrypted with service-issued keys
        usb_export_and_decrypt(con, state, work)
        step("11 USB cert-mode export: NX-0001 + INDEX decrypt with ws2, ws3, recovery; revoked ws1 refused "
             "[migration kernel]")
        power_off(con)

    with QemuConsole(argv, log + ".boot2") as con:
        con.boot(timeout=300)
        assert_volume_mounted(con, "boot 2")
        con.assert_transcript(rf"(?m)^cert: bundle seq {s7}, 3 recipients, valid until ",
                              "boot 2 did not restore the offline-loaded bundle")
        con.assert_transcript(r"tls-identity: renewed certificate restored, valid until ",
                              "boot 2 did not restore the renewed identity overlay")
        # Review m-6: the names the check used to look for ("sshd:
        # listening" / "sshd: started") are never printed at boot, so the
        # old `if listener in text` skipped silently every run.  sshd starts
        # after the prompt, once the network is up: wait for its line.
        con.wait_transcript(r"nexusai: sshd initialized on port 22", 120)
        text = con.transcript()
        restored_at = text.index("tls-identity: renewed certificate restored")
        assert text.index("nexusai: sshd initialized on port 22") > restored_at, \
            "sshd listener started before the identity restore"
        out = status(con)
        expect_in(out, "cert: identity renewed (bundle), valid until ", "boot 2 identity overlay")
        assert rows(audit_text(con), "identity-renewed") == 1, "identity-renewed audited more than once"
        step(f"boot 2: seq {s7} + renewed identity restored before listeners, identity-renewed audited once")
        out = crun(con, "format fs CONFIRM", timeout=SLOW)
        expect_in(out, "format: fs reformatted", "format fs")
        power_off(con)
    with QemuConsole(argv, log + ".boot3") as con:
        con.boot(timeout=300)
        assert_volume_mounted(con, "boot 3")
        out = status(con)
        expect_in(out, "cert: identity provisioned, valid until ", "boot 3 after format fs")
        con.assert_not_transcript(r"tls-identity: renewed certificate restored", "overlay survived format fs")
        step("boot 3 after format fs: provisioned identity served again")
        power_off(con)
    print(f"cert-sync: {len(STEPS)} steps in {time.monotonic() - t0:.0f}s", flush=True)


def ssh_cert_sync(port: int, key: str) -> tuple[int, str]:
    argv = ["ssh", "-tt", "-p", str(port), "-i", key,
            "-o", "BatchMode=yes", "-o", "IdentitiesOnly=yes",
            "-o", "PreferredAuthentications=publickey",
            "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null",
            "-o", "ConnectTimeout=60", "-o", "LogLevel=ERROR", "admin@127.0.0.1"]
    proc = subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, text=True)
    try:
        time.sleep(8)
        for line in ("cert sync\n", "exit\n"):
            try:
                proc.stdin.write(line)
                proc.stdin.flush()
            except (BrokenPipeError, OSError):
                break
            time.sleep(4)
        out, err = proc.communicate(timeout=120)
    except subprocess.TimeoutExpired:
        proc.kill()
        out, err = proc.communicate()
    return proc.returncode, out + err
