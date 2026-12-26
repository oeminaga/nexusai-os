"""test-mdm-lock: a management profile locks the device's own console
(2026-12-25).

Disk and keys as in scenarios/mdm.py.  SSH runs beside the serial console
with `nxdev`, as an administrator would use it.

- the lock arrives while a dialogue is open: the dialogue is closed, the hint
  is shown, the profile's `run-app` is `failed-locked`;
- anything but `mdm status|reboot|unlock` and `help` is refused, also `yes`,
  Python and history (up-arrow); a refused line is in neither log;
- LOCKED stands on the screen (screendump kept beside the serial log);
- `mdm reboot` restarts; the device comes back locked, a stray key does not
  stop the startup app;
- unlocking (the clock survives this restart): not over SSH, not for the agent, not with a
  wrong password; an Admin can, and the same profile does not lock it again;
- one damaged state file changes nothing and `mdm reset` is refused; with both
  damaged no profile is taken until `mdm reset`;
- a newer profile locks again, and one pushed over SSH lifts that lock;
- on the locked device `startup run` starts the startup app again, and nothing
  else does; not over SSH, not for the agent;
- `startup keep`: an app that ends at once comes back by itself, more slowly
  each time; Ctrl-C holds it, so that an Admin can unlock; it comes back.
"""
import os
import pathlib
import subprocess
import sys
import tempfile
import time

from harness import BANNER, PROMPT, QemuConsole, free_tcp_port, qemu_virt_argv
from qmp import Qmp
from scenarios.mdm import INC, RAN, deliver, set_clock

REPO = pathlib.Path(__file__).resolve().parents[3]
STATE = REPO / ".state"
HINT = "locked by management - here:"
PASSWORD = "Correct-Horse-7!"
UNLOCK = f"mdm unlock --by lab {PASSWORD} 000000"
MARK = "zebra-crossing-77"


class Ssh:
    def __init__(self, port, known_hosts):
        self.base = [sys.executable, str(REPO / "tools" / "nxdev.py"), "--host", "127.0.0.1",
                     "--port", str(port), "--user", "admin",
                     "--identity", str(STATE / "sshd_admin_ed25519"), "--known-hosts", str(known_hosts)]

    def __call__(self, *args, check=True):
        done = subprocess.run([*self.base, *args], stdin=subprocess.DEVNULL, capture_output=True, timeout=240)
        text = (done.stdout + done.stderr).decode("utf-8", "replace")
        assert not check or done.returncode == 0, f"nxdev {args}: rc={done.returncode}\n{text}"
        return text

    def wait(self, timeout=180):
        deadline = time.monotonic() + timeout
        while "profile-seq" not in (text := self("exec", "mdm status", check=False)):
            assert time.monotonic() < deadline, f"no SSH: {text[-500:]}"
            time.sleep(3)


def status(con, *wanted):
    out = con.run("mdm status", timeout=60)
    for want in wanted:
        assert want in out, f"mdm status lacks {want!r}: {out[-600:]}"
    return out


def run(kernel, log, cpu_args):
    disk = os.environ["NEXUSAI_MDM_TEST_DISK"]
    port = free_tcp_port()
    with tempfile.TemporaryDirectory(prefix="mdm-lock-") as temporary:
        root = pathlib.Path(temporary)
        fields = (STATE / "sshd_host_ed25519.pub").read_text().split()
        (root / "known_hosts").write_text(f"[127.0.0.1]:{port} {fields[0]} {fields[1]}\n")
        ssh = Ssh(port, root / "known_hosts")
        argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
            "-device", "virtio-gpu-pci",
            "-qmp", f"unix:{root}/qmp,server=on,wait=off",
            "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
            "-device", "virtio-blk-pci,drive=vdisk0",
            "-device", "virtio-net-pci,netdev=net0",
            "-netdev", f"user,id=net0,hostfwd=tcp:127.0.0.1:{port}-:22",
            "-rtc", "base=1990-01-01T00:00:00",
        ])
        with QemuConsole(argv, log) as con:
            scenario(con, ssh, root, pathlib.Path(log).with_suffix(".png"))
    print("mdm_lock: PASS")


def scenario(con, ssh, root, picture):
    con.boot(timeout=300)
    set_clock(con)
    con.run(f"user add lab admin {PASSWORD}", timeout=120)
    con.run(f"user confirm lab {PASSWORD} 000000", timeout=120)
    assert "not locked" in con.run(UNLOCK, timeout=120)
    status(con, "profile-seq 0", "lock off")

    # The lock finds a dialogue open.
    deliver(con, "lock1")
    con.send_line("vitals source wizard")
    con.wait_transcript(r"mdm: profile seq 5 applied, 2 command\(s\)", 90)
    con.wait_transcript(HINT, 30)
    con.wait_transcript(r"mdm: command 1 run-app ward-app not run: the device is locked", 60)
    con.wait_transcript(r"mdm: command 2 reboot waits", 60)
    status(con, "lock on", "command 1 failed-locked run-app ward-app", "command 2 needs-person reboot")

    qmp = Qmp(f"{root}/qmp")
    time.sleep(3)
    qmp.command("screendump", filename=str(picture.resolve()), format="png")

    for line in ("app run ward-app", "ls /", "yes", "cancel", "python", "mdm apply", "mdm report", "startup run x", "startup off",
                 "mdm status | cat", f"what is {MARK}", "time status",
                 f"mdm unlok --by lab {MARK} 000000"):
        out = con.run(line, timeout=60)
        assert HINT in out, f"locked, but {line!r} answered: {out[-400:]}"
    con.send_raw(b"\x1b[A\t")
    assert HINT in con.run("help", timeout=60)
    assert RAN not in con.transcript(), "an app ran on a locked device"
    out = con.run("mdm unlock --by lab wrong-password-1 000000", timeout=120)
    assert "denied: sign in" in out, out[-300:]
    status(con, "lock on")

    # SSH is not locked, and it does not unlock.
    ssh.wait()
    out = ssh("exec", "ls /sandbox")
    assert "ward-app" in out and HINT not in out, out[-400:]
    out = ssh("exec", UNLOCK, check=False)
    assert "only at the device's own console" in out, out[-400:]
    out = ssh("exec", f"fault as-agent {UNLOCK}", check=False)
    assert "mdm: denied" in out, out[-400:]
    for name in ("console.log", "audit.log"):
        ssh("pull", f"/var/log/{name}", str(root / name))
        text = (root / name).read_bytes()
        assert text and MARK.encode() not in text and PASSWORD.encode() not in text, \
            f"{name} is empty or holds a refused line"

    # Restarted by a person; it comes back locked, and with its app.
    status(con, "lock on")
    con.send_line("mdm reboot")
    con.expect("mdm: command 2 reboot in 10 s", 30)
    con.expect(BANNER, 300)
    con.expect(r"startup: running app ward-app in 5 s - press Ctrl-C", 180)
    con.send_raw(b"x")
    con.wait_transcript(RAN, 60)
    con.expect(PROMPT, 60)
    status(con, "lock on", "last-command 2", "command 2 done reboot")

    # Somebody closed the app: staff start it again, only there.
    before = con.transcript().count(RAN)
    ssh.wait()
    for line in ("startup run", "fault as-agent startup run"):
        out = ssh("exec", line, check=False)
        assert "startup: denied" in out, out[-400:]
    time.sleep(8)
    assert con.transcript().count(RAN) == before, "started from outside, or by itself"
    con.send_line("startup run")
    wait_runs(con, before + 1, 60)
    con.send_raw(b"\r")
    con.expect(PROMPT, 60)
    status(con, "lock on")

    out = con.run(UNLOCK, timeout=120)
    assert "mdm: unlocked; a newer profile" in out, out[-300:]
    con.run("mdm apply", timeout=120)
    status(con, "lock off local", "profile-seq 5")
    out = con.run("ls /sandbox", timeout=60)
    assert "ward-app" in out, f"still locked: {out[-300:]}"
    con.send_raw(b"\x1b[A")
    con.send_raw(b"\r")
    assert MARK not in con.run("history", timeout=60), "a refused line is in the history"

    # The state file.
    con.run("fault inject mdm-state-damage one", timeout=60)
    status(con, "lock off local", "profile-seq 5", "last-command 2")
    sign_in = f"--by lab {PASSWORD} 000000"
    out = con.run(f"mdm reset 5 2 {sign_in}", timeout=120)
    assert "nothing to reset" in out, out[-300:]
    con.run("fault inject mdm-state-damage both", timeout=60)
    deliver(con, "lock2")
    con.wait_transcript(r"mdm: profile refused \(MD09 ", 60)
    out = con.run("fault as-agent mdm reset 5 2 " + sign_in, timeout=60)
    assert "mdm: denied" in out, out[-300:]
    out = con.run(f"mdm reset 5 2 {sign_in}", timeout=120)
    assert "mdm: new state" in out, out[-300:]

    # Locked again; an administrator lifts it from outside.
    con.wait_transcript(r"mdm: profile seq 6 applied", 60)
    assert HINT in con.run("ls /", timeout=60)
    status(con, "lock on")
    ssh("push", str(root_of_profiles() / "free.conf"), f"{INC}/profile.conf")
    ssh("push", str(root_of_profiles() / "free.conf.sig"), f"{INC}/profile.conf.sig")
    con.wait_transcript(r"mdm: profile seq 7 applied", 90)
    assert "lock off local" not in status(con, "lock off", "profile-seq 7")
    out = con.run("ls /sandbox", timeout=60)
    assert "ward-app" in out, f"still locked: {out[-300:]}"

    # Kept running.  This app ends at once, so every start counts as failed.
    before = con.transcript().count(RAN)
    deliver(con, "keep")
    con.wait_transcript(r"mdm: profile seq 8 applied", 60)
    wait_runs(con, before + 3, 90)
    con.wait_transcript(r"startup: app ward-app starts in 40 s - press Ctrl-C", 60)
    con.send_raw(b"\x03")
    con.wait_transcript(r"startup: held", 20)
    held = con.transcript().count(RAN)
    status(con, "lock on", "startup ward-app keep")
    out = con.run(UNLOCK, timeout=60)
    assert "mdm: unlocked" in out, out[-300:]
    time.sleep(45)  # longer than the 40 s it would have waited
    assert con.transcript().count(RAN) == held, "Ctrl-C did not hold the app"
    # Nobody touches a key: it is back after two minutes.
    wait_runs(con, held + 1, 150)
    con.wait_transcript(r"startup: app ward-app starts in 60 s", 30)
    con.send_raw(b"\x03")
    out = con.run(f"startup off --by lab {PASSWORD} 000000", timeout=60)
    assert "startup: off" in out, out[-300:]
    held = con.transcript().count(RAN)
    time.sleep(65)
    assert con.transcript().count(RAN) == held, "it runs although it is off"


def wait_runs(con, count, timeout):
    deadline = time.monotonic() + timeout
    while con.transcript().count(RAN) < count:
        assert time.monotonic() < deadline, f"{con.transcript().count(RAN)} runs, not {count}"
        time.sleep(0.5)


def root_of_profiles():
    return STATE / "mdm-test" / "root" / "var" / "mdmtest"
