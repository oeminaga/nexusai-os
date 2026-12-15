"""test-startup-app: an app runs by itself after boot (2026-12-13).

`startup set <app> --by <admin> <password> <code>` saves the choice (local
console, Admin sign-in, never agent origin, audited); at the next
boot the console announces it, waits 5 seconds for a cancelling key and then
runs `app run <app>`.  Three boots on one disk:

1. nothing is configured, nothing runs; refusals (unknown app, bad name,
   agent origin via the test-only `fault as-agent`, a console write to the
   kernel-only file); `startup set door-alert`.
2. the app runs by itself before the first prompt; then the operator
   replaces it with a one-line script and boot 3 is armed.
3. a key inside the cancel window stops the launch; `startup off`.
"""
import os

from harness import QemuConsole, qemu_virt_argv

PW = "Correct-Horse-7!"
BY = f"--by lab {PW} 000000"

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))


def run(kernel, log, cpu_args):
    state = os.path.join(REPO, ".state")
    os.makedirs(state, exist_ok=True)
    disk = os.path.join(state, "startup-app-test.img")
    with open(disk, "wb") as fh:
        fh.truncate(128 * 1024 * 1024)
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        out = con.run("startup status", timeout=60)
        assert "at boot: nothing" in out, out[-300:]
        assert "startup: running" not in con.transcript(), "an app ran with nothing configured"
        # lab-no-mfa build: any six digits pass, the password is still checked.
        out = con.run(f"user add lab admin {PW}", timeout=120)
        assert "user: added lab (admin)" in out, out[-400:]
        out = con.run(f"user confirm lab {PW} 000000", timeout=120)
        assert "user: lab active" in out, out[-400:]
        out = con.run("startup set door-alert", timeout=60)
        assert "denied" in out, f"a change without an Admin sign-in was accepted: {out[-300:]}"
        out = con.run("startup set door-alert --by lab WrongPassw0rd! 000000", timeout=120)
        assert "denied" in out, f"a wrong password was accepted: {out[-300:]}"
        out = con.run("startup status", timeout=60)
        assert "at boot: nothing" in out, out[-300:]
        out = con.run(f"startup set no-such-app {BY}", timeout=120)
        assert "no app no-such-app" in out, out[-300:]
        out = con.run(f"startup set Bad/Name {BY}", timeout=120)
        assert "invalid app name" in out, out[-300:]
        out = con.run(f"fault as-agent startup set door-alert {BY}", timeout=120)
        assert "denied" in out, f"agent origin chose the startup app: {out[-300:]}"
        con.run("write /etc/agentic/startup.conf app door-alert", timeout=60)
        out = con.run("startup status", timeout=60)
        assert "at boot: nothing" in out, f"a console write reached the kernel-only file: {out[-300:]}"
        out = con.run(f"startup set door-alert {BY}", timeout=120)
        assert "runs at the next boot" in out, out[-300:]
        out = con.run("startup status", timeout=60)
        assert "saved: app door-alert" in out and "at boot: app run door-alert" in out, out[-300:]
        # A script that prints: boot 2 can see that it really ran.
        con.run("write /sandbox/door-alert/main.py print('startup app ran')", timeout=60)
    with QemuConsole(argv, log + ".boot2") as con:
        con.boot(timeout=300)
        con.wait_transcript(r"startup: running app door-alert in 5 s", 120)
        con.wait_transcript(r"startup app ran", 120)
        # The console is the operator's again afterwards.
        assert "/" in con.run("pwd", timeout=120)
    with QemuConsole(argv, log + ".boot3") as con:
        con.boot(timeout=300)
        # A key inside the cancel window stops the launch.
        con.wait_transcript(r"press any key to cancel", 120)
        con.send_raw(b"x")
        con.wait_transcript(r"startup: cancelled by a key", 60)
        out = con.run(f"startup off {BY}", timeout=120)
        assert "startup: off" in out, out[-300:]
        out = con.run("startup status", timeout=60)
        assert "at boot: nothing" in out, out[-300:]
        assert "startup app ran" not in con.transcript(), "the cancelled startup app ran anyway"
    print("startup_app: PASS")
