"""test-usb-signin: the on-screen USB sign-in window, typed into (2026-11-16).

Plan docs/superpowers/plans/2026-11-16-usb-mtp-board-transport.md Task 6.
One boot (fresh virtio disk, provisioned FS key, `usb-mtp` +
`display-virtio-gpu`, console notices on).  `usb share window` opens
`assets/usb/usb_share.nxui`; real key presses arrive over QMP through the
virtio keyboard (the path a USB keyboard takes on a board).  The window's
`usbsignin` / `usbstop` are native kernel actions, so the password and the
code never enter Python, the console or the log.  The test proves that:
- a wrong code is refused in the window and audited as `session_denied`;
- the right code starts the session (`session_start`); in the default
  encrypted `msc` setup the window itself prepares the drive and reaches the
  sharing state (no loopback, no main loop while the window is open); closing
  the window with ESC ends it (`session_end`, `usb share status` = last ended: stopped);
- neither the password (after the console-side user setup, which has to type
  it) nor anything shaped like a session passphrase reaches the serial line,
  and neither reaches /var/log/console.log.
"""
import os
import re
import tempfile
import time

from harness import PROMPT, QemuConsole, qemu_virt_argv
from qmp import Qmp
from user_helpers import log_tail, secret_from, totp

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

ADMIN_PW = "Adm1nPassw0rd!"
# Typed over QMP: lowercase letters and digits only (qmp.type_text).
NURSE_PW = "nurs3signinpassw0rd"
SLOW = 300  # PBKDF2 600k iterations under TCG
CONTENT = "NexusAI sign-in window scenario recording"
PASSPHRASE_RE = r"[0-9a-hjkmnp-tv-z]{5}(-[0-9a-hjkmnp-tv-z]{5}){5}"

_MARK = [0]


def _events(con, *actions):
    """`log show event` up to a unique sentinel (see scenarios/usb_mtp.py)."""
    _MARK[0] += 1
    mark = f"EVEND{_MARK[0]:04d}x{os.getpid()}"
    start = len(con.transcript())
    con.send_line("log show event")
    con.send_line(f"echo {mark}")
    con.expect(rf"(?m)^{mark}\s*$", 120)
    con.expect(PROMPT, 60)
    out = con.transcript()[start:]
    for a in actions:
        assert f"action={a}" in out, f"no {a} event in audit.log: {out[-1500:]}"
    return out


def _expect_in(out, text, what):
    assert text in out, f"{what}: expected {text!r} in {out[-800:]}"


def _wait_window(qmp, con, shots, tag, timeout=180):
    """The window is up when the screen stops matching the console screen it
    replaced and has been stable for a moment (ui.load + first full draw)."""
    base = os.path.join(shots, f"{tag}-before.ppm")
    qmp.screendump(base)
    with open(base, "rb") as fh:
        before = fh.read()
    con.send_line("usb share window")
    con.expect(r"usb: sign-in window - ", 120)
    deadline = time.time() + timeout
    cur = os.path.join(shots, f"{tag}-window.ppm")
    last = None
    while time.time() < deadline:
        time.sleep(1.0)
        qmp.screendump(cur)
        with open(cur, "rb") as fh:
            now = fh.read()
        if now != before and now == last:
            time.sleep(1.0)
            return
        last = now
    raise AssertionError(f"sign-in window never appeared ({tag})")


def _type_form(qmp, user, password, code):
    # Focus order: user -> password -> code (ENTER there = Sign in).
    qmp.type_text(user)
    qmp.tap("tab")
    qmp.type_text(password)
    qmp.tap("tab")
    qmp.type_text(code)
    qmp.tap("ret")


def run(kernel, log, cpu_args):
    state = os.path.join(REPO, ".state")
    os.makedirs(state, exist_ok=True)
    disk = os.path.join(state, "usb-signin-test.img")
    with open(disk, "wb") as fh:
        fh.truncate(128 * 1024 * 1024)
    sock = os.path.join(tempfile.mkdtemp(prefix="nxq"), "qmp.sock")
    shots = os.path.join(os.path.dirname(os.path.abspath(log)), "usb-signin-shots")
    os.makedirs(shots, exist_ok=True)
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-device", "virtio-keyboard-pci",
        "-device", "virtio-mouse-pci",
        "-qmp", f"unix:{sock},server=on,wait=off",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ])

    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        qmp = Qmp(sock)
        try:
            # Users: admin (bootstrap) and a clinician.  The clinician's
            # password is typed on the console here and nowhere else.
            out = con.run(f"user add admin1 admin {ADMIN_PW}", timeout=SLOW)
            a = secret_from(out)
            _expect_in(con.run(f"user confirm admin1 {ADMIN_PW} {a.fresh()}", timeout=SLOW),
                       "user: admin1 active", "confirm admin1")
            out = con.run(f"user add nurse1 clinician {NURSE_PW} --by admin1 {ADMIN_PW} {a.fresh()}", timeout=SLOW)
            n = secret_from(out)
            _expect_in(con.run(f"user confirm nurse1 {NURSE_PW} {n.fresh()}", timeout=SLOW),
                       "user: nurse1 active", "confirm nurse1")
            setup_end = len(con.transcript())

            # One exported recording, sharing on (both by the admin).
            con.run("rec create scan1", timeout=60)
            _expect_in(con.run(f"rec append scan1 {CONTENT}", timeout=60), "rec: appended", "rec append")
            _expect_in(con.run(f"rec export scan1 --by admin1 {ADMIN_PW} {a.fresh()}", timeout=SLOW),
                       "rec: exported scan1", "rec export")
            _expect_in(con.run(f"usb share enable --by admin1 {ADMIN_PW} {a.fresh()}", timeout=SLOW),
                       "usb: sharing enabled", "enable")

            # 1. Wrong code: refused in the window, audited.
            _wait_window(qmp, con, shots, "deny")
            good = totp(n.secret, time.time())
            wrong = f"{(int(good) + 500_000) % 1_000_000:06d}"
            _type_form(qmp, "nurse1", NURSE_PW, wrong)
            con.expect(r"usb: sign-in window: refused", SLOW)
            time.sleep(1.0)
            qmp.screendump(os.path.join(shots, "deny-refused.ppm"))
            qmp.tap("esc")
            con.expect(PROMPT, 120)
            _events(con, "session_denied")
            _expect_in(con.run("usb share status", timeout=60), "usb: no session", "no session after a refusal")

            # 2. Right code: the session starts; ESC closes the window and
            # ends it (plan ruling: closing the window = Stopped).
            _wait_window(qmp, con, shots, "ok")
            _type_form(qmp, "nurse1", NURSE_PW, n.fresh())
            con.expect(r"usb: share started for nurse1 from the sign-in window \(encrypted\)", SLOW)
            # Final-review fix 1 (2026-11-21): default settings = encrypted
            # mode + `msc` transport, one released export, NO loopback hold.
            # The window holds the console (the main loop is parked), so only
            # the window's own loop can prepare the AE-2 tags: the window
            # must reach "Sharing with the PC as", not stay at "Preparing
            # files 0%" (the bug: preparation ran from the main loop only).
            con.expect(r"usb: sign-in window: preparing", 60)
            con.expect(r"usb: drive ready", 120)
            con.expect(r"usb: sign-in window: sharing", 60)
            # Let one label refresh (<= 1 s) land, for the screenshot.
            time.sleep(2.0)
            qmp.screendump(os.path.join(shots, "ok-signed-in.ppm"))
            qmp.tap("esc")
            con.expect(PROMPT, 120)
        finally:
            qmp.close()

        _expect_in(con.run("usb share status", timeout=60),
                   "usb: no session (last ended: stopped)", "closing the window did not end the session")
        ev = _events(con, "session_start", "session_end")
        assert ev.rfind("action=session_start") < ev.rfind("action=session_end"), \
            f"session_end not after session_start: {ev[-1500:]}"
        tail = log_tail(con)

    text = con.transcript()
    assert "Traceback" not in text, f"a Python traceback was printed (log: {log})"
    after_setup = text[setup_end:]
    assert NURSE_PW not in after_setup, "the window's password reached the serial line"
    m = re.search(PASSPHRASE_RE, text)
    assert m is None, f"a passphrase-shaped string reached the serial line: {m.group(0)!r}"
    assert NURSE_PW not in tail, "the password reached /var/log/console.log"
    assert re.search(PASSPHRASE_RE, tail) is None, "a passphrase reached /var/log/console.log"
    with open(log, "r", errors="replace") as fh:
        whole = fh.read()
    assert re.search(PASSPHRASE_RE, whole) is None, "a passphrase-shaped string is in the serial log file"
