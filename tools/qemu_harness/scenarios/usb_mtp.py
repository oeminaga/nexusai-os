"""test-usb-mtp: USB recording export above the driver, end to end (2026-11-16).

Spec: docs/superpowers/specs/2026-11-15-usb-mtp-recording-export-design.md;
plan: docs/superpowers/plans/2026-11-16-mtp-export-service.md Tasks 4-5.

One boot (fresh virtio disk, provisioned FS key, kernel built with
`usb-mtp`).  QEMU cannot be a USB device, so the PC side is the in-kernel
loopback `usb share selftest`, driving the same MTP responder the DWC3
gadget will (plan 3).

Part A (service): sharing off by default; only Admin enables it; Patient may
not export or share; `rec export` records the sha256; sign-in refusals are
audited; the passphrase never reaches /var/log/console.log; removing the
signed-in user ends the session; plain mode needs Admin and records the
attestation; unexport; the audit chain verifies.

Part B (loopback): no storage before sign-in; signed in, the PC lists one
`<name>.zip`, its bytes decrypt with pyzipper under the on-screen passphrase,
partial reads equal the whole read, every write op is refused; an object
unexported mid-session disappears; plain mode serves the raw bytes.

Plan 3 Task 4: the loopback goes through the bulk packet layer
(`usb_mtp_transport`), so every selftest also checks `packet layer ok`, and
the StoreAdded / StoreRemoved events arrive after sign-in / session end.
"""
import hashlib
import os
import re
import subprocess
import sys

from harness import PROMPT, QemuConsole, qemu_virt_argv
from user_helpers import log_tail, secret_from

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

ADMIN_PW = "Adm1nPassw0rd!"
NURSE_PW = "Nurs3Passw0rd!"
PAT_PW = "Pat1entPassw0rd!"
SLOW = 300  # PBKDF2 600k iterations under TCG
CONTENT = "NexusAI MTP scenario recording 0123456789"
PASS_RE = r"usb: share passphrase \(secret, shown once\): ([0-9a-hjkmnp-tv-z]{5}(?:-[0-9a-hjkmnp-tv-z]{5}){5})"

FORBIDDEN = [ADMIN_PW, NURSE_PW, PAT_PW]


def _run(con, line, timeout=SLOW):
    """Run a console line, then prove nothing secret reached the log."""
    out = con.run(line, timeout=timeout)
    tail = log_tail(con)
    for f in FORBIDDEN:
        assert f not in tail, f"secret leaked into /var/log/console.log after: {line.split()[:3]}"
    return out


def _expect_in(out, text, what):
    assert text in out, f"{what}: expected {text!r} in {out[-800:]}"


_MARK = [0]


def _events(con, *actions):
    """Assert each `action=<a>` is in the tail of /var/log/audit.log.
    `log show event` prints only the last 4 KiB and every console command
    adds events, so this runs right after the action it checks; read to a
    unique sentinel (event reasons may contain anything, prompts included)."""
    _MARK[0] += 1
    mark = f"EVEND{_MARK[0]:04d}x{os.getpid()}"
    start = len(con.transcript())
    con.send_line("log show event")
    con.send_line(f"echo {mark}")
    con.expect(rf"(?m)^{mark}\s*$", 120)
    con.expect(PROMPT, 60)
    out = con.transcript()[start:]
    if any(f"action={a}" not in out for a in actions):
        # The file may have rotated since: the row is then the end of the old one.
        out += con.run("tail -n 12 /var/log/audit.log.1", timeout=60)
    for a in actions:
        assert f"action={a}" in out, f"no {a} event in audit.log: {out[-1500:]}"
    for f in FORBIDDEN:
        assert f not in out, "secret in audit.log"
    return out


def _selftest(con):
    out = _run(con, "usb share selftest", SLOW)
    _expect_in(out, "mtp-selftest: done", "selftest did not finish")
    # Plan 3 Task 4: every command went in as 512-byte bulk-OUT packets and
    # every reply was reassembled from the IN side with correct framing.
    _expect_in(out, "mtp-selftest: packet layer ok", "packet layer")
    return out


def _check_zip(hexdata, passphrase, plain, scratch):
    zpath = os.path.join(scratch, "usb-mtp-scan1.zip")
    ppath = os.path.join(scratch, "usb-mtp-scan1.plain")
    with open(zpath, "wb") as fh:
        fh.write(bytes.fromhex(hexdata))
    with open(ppath, "wb") as fh:
        fh.write(plain)
    r = subprocess.run(
        [sys.executable, os.path.join(REPO, "tools", "zip_aes_check.py"), zpath, passphrase, "--expect-file", ppath],
        capture_output=True,
        text=True,
    )
    assert r.returncode == 0, f"package did not decrypt: {r.stdout} {r.stderr}"
    assert "zip_aes_check: scan1 OK" in r.stdout, r.stdout


def run(kernel, log, cpu_args):
    state = os.path.join(REPO, ".state")
    os.makedirs(state, exist_ok=True)
    disk = os.path.join(state, "usb-mtp-test.img")
    with open(disk, "wb") as fh:
        fh.truncate(128 * 1024 * 1024)
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ])
    plain = CONTENT.encode()
    sha = hashlib.sha256(plain).hexdigest()

    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        boot = con.transcript()
        assert "usb export: sharing disabled, mode encrypted, 0 exported" in boot, boot[-1500:]

        # Users: admin (bootstrap), a clinician, a patient.
        out = _run(con, f"user add admin1 admin {ADMIN_PW}")
        a = secret_from(out)
        FORBIDDEN.append(a.secret)
        _expect_in(_run(con, f"user confirm admin1 {ADMIN_PW} {a.fresh()}"), "user: admin1 active", "confirm admin1")
        users = {}
        for name, role, pw in (("nurse1", "clinician", NURSE_PW), ("pat1", "patient", PAT_PW)):
            out = _run(con, f"user add {name} {role} {pw} --by admin1 {ADMIN_PW} {a.fresh()}")
            c = secret_from(out)
            FORBIDDEN.append(c.secret)
            _expect_in(_run(con, f"user confirm {name} {pw} {c.fresh()}"), f"user: {name} active", f"confirm {name}")
            users[name] = (pw, c)
        n_pw, n = users["nurse1"]
        p_pw, p = users["pat1"]

        _run(con, "rec create scan1", 60)
        _expect_in(_run(con, f"rec append scan1 {CONTENT}", 60), "rec: appended", "rec append")
        _expect_in(_run(con, "rec cat scan1", 60), CONTENT, "rec cat")

        # Sharing is off until an Admin turns it on.
        out = _run(con, f"usb share start --by nurse1 {n_pw} {n.fresh()}")
        _expect_in(out, "usb: sharing is disabled", "share while disabled")
        out = _run(con, f"usb share enable --by nurse1 {n_pw} {n.fresh()}")
        _expect_in(out, "user: needs an admin", "clinician enabled sharing")
        out = _run(con, f"usb share enable --by admin1 {ADMIN_PW} {a.fresh()}")
        _expect_in(out, "usb: sharing enabled", "enable")
        _events(con, "settings")

        # Only Admin / Clinician export; the sha256 is recorded at export.
        out = _run(con, f"rec export scan1 --by pat1 {p_pw} {p.fresh()}")
        _expect_in(out, "usb: role not allowed to export", "patient exported")
        # A closed recording folder (`fs acl`) is not exported.
        _run(con, "fs acl set deny /rec/", 60)
        out = _run(con, f"rec export scan1 --by nurse1 {n_pw} {n.fresh()}")
        _expect_in(out, "rec: denied by ACL", "closed recording exported")
        _run(con, "fs acl remove /rec/", 60)
        out = _run(con, f"rec export scan1 --by nurse1 {n_pw} {n.fresh()}")
        _expect_in(out, f"rec: exported scan1 sha256 {sha}", "export")
        assert sha in _events(con, "export"), "export event without the sha256"
        _expect_in(_run(con, "rec exported", 60), "scan1", "rec exported")
        # A rule set after the export hides the copy as well.
        _run(con, "fs acl set deny /rec/", 60)
        assert "scan1" not in _run(con, "rec exported", 60), "closed export listed"
        _expect_in(_run(con, "cat /export/scan1", 60), "denied by ACL", "closed copy read")
        _run(con, "fs acl remove /rec/", 60)

        # Part B: no storage before sign-in.
        out = _selftest(con)
        _expect_in(out, "mtp-selftest: storages=0", "storage visible before sign-in")
        assert "mtp-selftest: object" not in out, out[-800:]
        assert "mtp-selftest: event" not in out, f"event before sign-in: {out[-800:]}"

        # Sign-in refusals.
        out = _run(con, f"usb share start --by pat1 {p_pw} {p.fresh()}")
        _expect_in(out, "usb: role not allowed to export", "patient started a share")
        out = _run(con, f"usb share start --by nurse1 wrongpassword {n.fresh()}")
        _expect_in(out, "user: bad credentials", "wrong password accepted")
        _events(con, "session_denied")

        # Signed in (encrypted): passphrase shown once, never logged.
        out = _run(con, f"usb share start --by nurse1 {n_pw} {n.fresh()}")
        _expect_in(out, "usb: share started for nurse1 (encrypted)", "share start")
        m = re.search(PASS_RE, out)
        assert m, f"no passphrase line: {out[-800:]}"
        passphrase = m.group(1)
        FORBIDDEN.append(passphrase)
        _events(con, "session_start")
        _expect_in(_run(con, "usb share status", 60), "usb: session nurse1 encrypted files=0 bytes=0", "status")

        # Part B: signed in, the PC sees and can decrypt the package.
        out = _selftest(con)
        _expect_in(out, "mtp-selftest: storages=1", "storage after sign-in")
        _expect_in(out, "mtp-selftest: event StoreAdded", "StoreAdded event after sign-in")
        size = 148 + 2 * len("scan1") + len(plain)
        assert re.search(rf"mtp-selftest: object h=1 name=scan1\.zip size={size} sha256=[0-9a-f]{{64}}", out), out[-800:]
        hx = re.search(r"mtp-selftest: hex h=1 ([0-9a-f]+)", out)
        assert hx, f"no hex line: {out[-800:]}"
        _check_zip(hx.group(1), passphrase, plain, state)
        _expect_in(out, "mtp-selftest: partial ok", "partial reads")
        _expect_in(out, "mtp-selftest: write-refused 9/9", "write ops")
        assert sha in _events(con, "object_read"), "object_read event without the sha256"

        # Review fix (Task 4): a cursor is bound to the session that audited
        # it.  A PC mid-copy under nurse1; the share is stopped and admin1
        # signs in; the held transfer must stall with no byte served and
        # admin1's tally at 0 (handle 1 exists again in the new session).
        _expect_in(_run(con, "usb share selftest hold", SLOW), "mtp-selftest: hold h=1 first chunk 64 bytes", "hold")
        _expect_in(_run(con, "usb share stop", 60), "usb: share stopped", "stop mid-copy")
        out = _run(con, f"usb share start --by admin1 {ADMIN_PW} {a.fresh()}")
        _expect_in(out, "usb: share started for admin1 (encrypted)", "second session")
        m2 = re.search(PASS_RE, out)
        assert m2, f"no passphrase line: {out[-800:]}"
        FORBIDDEN.append(m2.group(1))
        _expect_in(_run(con, "usb share selftest resume", SLOW), "mtp-selftest: cursor bound ok", "cursor bound to its session")
        _expect_in(_run(con, "usb share stop", 60), "usb: share stopped", "stop second session")
        out = _run(con, f"usb share start --by nurse1 {n_pw} {n.fresh()}")
        _expect_in(out, "usb: share started for nurse1 (encrypted)", "nurse1 again")
        m3 = re.search(PASS_RE, out)
        assert m3, f"no passphrase line: {out[-800:]}"
        FORBIDDEN.append(m3.group(1))

        # Review Focus 2: unexported mid-session = gone from the PC.
        _expect_in(_run(con, f"rec unexport scan1 --by admin1 {ADMIN_PW} {a.fresh()}"), "rec: unexported scan1", "unexport")
        _events(con, "unexport")
        out = _selftest(con)
        _expect_in(out, "mtp-selftest: storages=1", "storage after unexport")
        assert "mtp-selftest: object" not in out, f"unexported object still listed: {out[-800:]}"
        out = _run(con, f"rec export scan1 --by admin1 {ADMIN_PW} {a.fresh()}")
        _expect_in(out, f"rec: exported scan1 sha256 {sha}", "re-export")

        # Removing the signed-in user ends the session (plan 1 deferral).
        _expect_in(_run(con, f"user remove nurse1 --by admin1 {ADMIN_PW} {a.fresh()}"), "user: removed nurse1", "remove")
        _expect_in(_run(con, "usb share status", 60), "usb: no session (last ended: user_removed)", "revocation")
        assert "user_removed" in _events(con, "session_end"), "session_end without the reason"
        out = _selftest(con)
        _expect_in(out, "mtp-selftest: storages=0", "storage after the user was removed")
        _expect_in(out, "mtp-selftest: event StoreRemoved", "StoreRemoved event after the session ended")

        # Plain mode: Admin only, attested; raw bytes, no passphrase.
        out = _run(con, f"usb export mode plain --by admin1 {ADMIN_PW} {a.fresh()}")
        _expect_in(out, "usb: export mode plain (attested: site workstations are full-disk encrypted)", "plain mode")
        out = _run(con, f"usb share start --by admin1 {ADMIN_PW} {a.fresh()}")
        _expect_in(out, "usb: share started for admin1 (plain)", "plain share")
        assert "passphrase" not in out, out[-800:]
        out = _selftest(con)
        _expect_in(out, f"mtp-selftest: object h=1 name=scan1 size={len(plain)} sha256={sha}", "plain object")
        assert "mtp-selftest: hex" not in out, "plain bytes dumped to the console"
        _expect_in(_run(con, "usb share stop", 60), "usb: share stopped", "stop")
        _expect_in(_run(con, "usb share status", 60), "usb: no session (last ended: stopped)", "status after stop")

        _expect_in(_run(con, f"rec unexport scan1 --by admin1 {ADMIN_PW} {a.fresh()}"), "rec: unexported scan1", "unexport")
        _expect_in(_run(con, "rec exported", 60), "rec: no exports", "rec exported empty")

        # Review I-4: an Admin can clear the export area without `format fs`
        # (the recovery for a corrupt manifest), audited.
        out = _run(con, f"rec export scan1 --by admin1 {ADMIN_PW} {a.fresh()}")
        _expect_in(out, f"rec: exported scan1 sha256 {sha}", "export before reset")
        out = _run(con, f"usb export reset --by admin1 {ADMIN_PW} {a.fresh()}")
        _expect_in(out, "usb: export area reset, 1 file removed", "reset")
        _events(con, "reset")
        _expect_in(_run(con, "rec exported", 60), "rec: no exports", "rec exported after reset")

        out = _run(con, "audit verify", 120)
        _expect_in(out, "audit: in-memory chain OK", "chain")
        _expect_in(out, "audit: persisted chain OK", "persisted chain")
