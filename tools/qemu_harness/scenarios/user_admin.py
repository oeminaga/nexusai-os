"""test-user-admin: device user management end to end (2026-11-15, review
fixes 2026-11-16).

Spec: docs/superpowers/specs/2026-11-15-usb-mtp-recording-export-design.md §0;
plan: docs/superpowers/plans/2026-11-15-device-user-management.md.

Boot 1 (fresh persistent virtio disk, provisioned FS key):
* the first admin is created at the local console without credentials
  (bootstrap) and confirmed with its own password + a TOTP code computed here
  on the host (HMAC-SHA256, 30 s, 6 digits — the kernel's `auth::mfa`);
* a password typed with a backspace (line-editor redraw) must not reach
  /var/log/console.log (review #1);
* `confirm` on an active user is refused without touching its lockout (#3),
  `user list` needs an admin (#4), a second bootstrap is refused once an
  admin is active;
* clinicians are added with `--by` and confirm themselves (wrong password
  first: refused, code not consumed);
* refusals: wrong credentials, removing / re-enrolling the last admin (#5),
  a TOTP code replayed inside its step;
* removing a user in the MIDDLE of the registry keeps later users working
  (rbac slot compaction), reset-password works;
* no TOTP secret and no password in /var/log/console.log.

Boot 2 (same disk): users came back from /etc/agentic/users.db, the restored
admin signs in, and a new user gets a fresh id — ids are never reused (#6).
"""
import os
import re

from harness import PROMPT, QemuConsole, qemu_virt_argv
from user_helpers import Codes, log_tail, secret_from, totp  # noqa: F401

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

ADMIN_PW = "Adm1nPassw0rd!"
NURSE_PW = "Nurs3Passw0rd!"
NURSE2_PW = "Nurs3TwoPassw0rd!"
NURSE2_NEW_PW = "Nurs3TwoNewPassw0rd!"
SLOW = 300  # PBKDF2 600k iterations under TCG


_totp = totp
_secret = secret_from
_log_tail = log_tail


FORBIDDEN = [ADMIN_PW, NURSE_PW, NURSE2_PW, NURSE2_NEW_PW]


def _run(con, line, timeout=60):
    """Run a console line, then prove nothing secret reached the log."""
    out = con.run(line, timeout=timeout)
    tail = _log_tail(con)
    for f in FORBIDDEN:
        assert f not in tail, f"secret/password leaked into /var/log/console.log after: {line.split()[:2]}"
    return out


def run(kernel, log, cpu_args):
    state = os.path.join(REPO, ".state")
    os.makedirs(state, exist_ok=True)
    disk = os.path.join(state, "user-admin-test.img")
    with open(disk, "wb") as fh:
        fh.truncate(128 * 1024 * 1024)
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ])

    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        assert "user store: none" in con.transcript(), con.transcript()[-1500:]

        out = _run(con, "user list", 60)
        assert "user: needs an admin" in out, f"unauthenticated list: {out[-500:]}"

        out = _run(con, f"user add admin1 admin {ADMIN_PW}", SLOW)
        assert "user: added admin1 (admin)" in out, f"bootstrap add: {out[-800:]}"
        assert re.search(r"user: totp uri otpauth://totp/NexusAI:admin1\?secret=", out), out[-800:]
        a = _secret(out)
        FORBIDDEN.append(a.secret)

        out = _run(con, f"user confirm admin1 {ADMIN_PW} {a.fresh()}", SLOW)
        assert "user: admin1 active" in out, f"confirm: {out[-500:]}"

        # #1: typo + backspace makes the line editor redraw the whole line,
        # password included.  The redraw must not be teed to console.log.
        con.send_line(f"user list --by admin1 {ADMIN_PW}Z\x7f {a.fresh()}")
        con.expect(r"admin1\s+admin\s+active", SLOW)
        con.expect(PROMPT, 60)
        tail = _log_tail(con)
        assert re.search(r"admin1\s+admin\s+active", tail), "list output not in the log tail: check is vacuous"
        assert ADMIN_PW not in tail, "password from a line-edit redraw leaked into console.log"

        # #3: confirm on an active user is refused before any code check.
        out = _run(con, f"user confirm admin1 {ADMIN_PW} 000000", SLOW)
        assert "user: already active" in out, f"confirm on active user: {out[-500:]}"

        out = _run(con, "user add sneaky admin Passw0rd1234", 120)
        assert "user: not allowed" in out, f"second bootstrap not refused: {out[-500:]}"

        out = _run(con, f"user add nurse1 clinician {NURSE_PW} --by admin1 {ADMIN_PW} {a.fresh()}", SLOW)
        assert "user: added nurse1 (clinician)" in out, f"add nurse1: {out[-800:]}"
        n1 = _secret(out)
        FORBIDDEN.append(n1.secret)

        code = n1.fresh()
        out = _run(con, f"user confirm nurse1 wrongpassword {code}", SLOW)
        assert "user: bad credentials" in out, f"confirm with wrong password: {out[-500:]}"
        out = _run(con, f"user confirm nurse1 {NURSE_PW} {code}", SLOW)  # code not consumed above
        assert "user: nurse1 active" in out, f"confirm nurse1: {out[-500:]}"

        out = _run(con, f"user add nurse2 clinician {NURSE2_PW} --by admin1 {ADMIN_PW} {a.fresh()}", SLOW)
        assert "user: added nurse2 (clinician)" in out, f"add nurse2: {out[-800:]}"
        n2 = _secret(out)
        FORBIDDEN.append(n2.secret)

        out = _run(con, f"user list --by nurse1 {NURSE_PW} {n1.fresh()}", SLOW)
        assert "user: needs an admin" in out, f"clinician listed users: {out[-500:]}"

        out = _run(con, "user add x clinician Passw0rd123 --by admin1 wrongpassword 000000", SLOW)
        assert "user: bad credentials" in out, f"wrong credentials accepted: {out[-500:]}"

        out = _run(con, f"user remove admin1 --by admin1 {ADMIN_PW} {a.fresh()}", SLOW)
        assert "user: would leave no active admin" in out, f"last admin removable: {out[-500:]}"
        out = _run(con, f"user remove nurse1 --by admin1 {ADMIN_PW} {a.last_code}", SLOW)
        assert "user: bad credentials" in out, f"replayed code accepted: {out[-500:]}"

        # #5: re-enrolling the only admin would leave nobody to use --by.
        out = _run(con, f"user reset-mfa admin1 --by admin1 {ADMIN_PW} {a.fresh()}", SLOW)
        assert "user: would leave no active admin" in out, f"last admin reset-mfa: {out[-500:]}"

        # Middle of the registry (admin1, nurse1, [nurse2 pending]).
        out = _run(con, f"user remove nurse1 --by admin1 {ADMIN_PW} {a.fresh()}", SLOW)
        assert "user: removed nurse1" in out, f"remove nurse1: {out[-500:]}"

        out = _run(con, f"user reset-password nurse2 {NURSE2_NEW_PW} --by admin1 {ADMIN_PW} {a.fresh()}", SLOW)
        assert "user: password reset for nurse2" in out, f"reset-password: {out[-500:]}"
        out = _run(con, f"user confirm nurse2 {NURSE2_PW} {n2.fresh()}", SLOW)
        assert "user: bad credentials" in out, f"old password still works: {out[-500:]}"
        out = _run(con, f"user confirm nurse2 {NURSE2_NEW_PW} {n2.last_code}", SLOW)
        assert "user: nurse2 active" in out, f"confirm nurse2: {out[-500:]}"
        # nurse2 was installed into rbac after nurse1's slot was compacted out.
        out = _run(con, f"user list --by nurse2 {NURSE2_NEW_PW} {n2.fresh()}", SLOW)
        assert "user: needs an admin" in out, f"nurse2 cannot sign in: {out[-500:]}"

        out = _run(con, f"user list --by admin1 {ADMIN_PW} {a.fresh()}", SLOW)
        assert re.search(r"admin1\s+admin\s+active\s+id=1", out), f"list: {out[-500:]}"
        assert re.search(r"nurse2\s+clinician\s+active\s+id=3", out), f"list: {out[-500:]}"
        assert "nurse1" not in out, f"removed user listed: {out[-500:]}"


    with QemuConsole(argv, log + ".boot2") as con:
        con.boot(timeout=300)
        assert "user store: 2 users loaded" in con.transcript(), con.transcript()[-1500:]
        a.last_step = None
        out = _run(con, f"user add nurse3 clinician {NURSE_PW} --by admin1 {ADMIN_PW} {a.fresh()}", SLOW)
        assert "user: added nurse3 (clinician)" in out, f"restored admin cannot sign in: {out[-500:]}"
        out = _run(con, f"user list --by admin1 {ADMIN_PW} {a.fresh()}", SLOW)
        assert re.search(r"nurse2\s+clinician\s+active\s+id=3", out), f"boot2 list: {out[-500:]}"
        # #6: nurse1's id 2 is never handed out again.
        assert re.search(r"nurse3\s+clinician\s+pending\s+id=4", out), f"id reused: {out[-500:]}"
