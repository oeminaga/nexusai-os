"""test-app-profile: how the OS treats an app with `app.profile` (2026-12-25).

The app tests/fixtures/app_profile_app/ward-test is built into the image and is
its startup app, as `make flash VENDOR_APPS=... STARTUP_APP=...` does it.

Boot 1: run 0 crashes and comes back, with its state; run 1 gives no sign of
life, is stopped and comes back; run 2 ends and stays ended.  The state is in
memory only until an Admin allows storage.  Nobody reads the folder of the
states; no script at the prompt has one.  QEMU is then killed: a power cut.
Boot 2: the state is there; three crashes right after a restore set it aside.
Boot 3: an Admin brings it back; changed code starts empty; a broken profile is named
and the app runs without it.  The state's text is never on the console.
Boot 4: the last change of an app that then only waited is there.
"""
import os
import re
import time

from harness import QemuConsole, qemu_virt_argv

PW = "Correct-Horse-7!"
BY = f"--by lab {PW} 000000"
SECRET = "zebra-crossing-77"
REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))


def expect(out, *wanted):
    for want in wanted:
        assert want in out, f"{want!r} is missing in: {out[-700:]}"


def run(kernel, log, cpu_args):
    disk = os.path.join(REPO, ".state", "app-profile-test.img")
    with open(disk, "wb") as fh:
        fh.truncate(128 * 1024 * 1024)
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        con.wait_transcript(r"startup: running app ward-test in 5 s", 120)
        con.wait_transcript(r"kept in memory only: an Admin has not allowed", 60)
        con.wait_transcript(r"WARD run 0 old: none", 60)
        con.wait_transcript(r"WARD too large: the state is larger than app\.profile allows", 30)
        con.wait_transcript(r"startup: app ward-test starts in 5 s", 60)
        con.wait_transcript(r"WARD run 1 old: .*s ago", 60)
        con.wait_transcript(r"python: stopped: no sign of life", 60)
        con.wait_transcript(r"WARD run 2 old: ", 90)
        con.wait_transcript(r"WARD done", 30)

        expect(con.run("startup status", timeout=60), "app run ward-test", "after a crash, after 6 s without")
        expect(con.run("app profile ward-test", timeout=60), "on-crash restart", "on-hang 6 s", "not allowed for this code")
        expect(con.run("app state", timeout=60), "ward-test:", "bytes in memory")
        out = con.run("python from app import save; save(1)", timeout=60)
        expect(out, "NotKept")

        expect(con.run(f"user add lab admin {PW}", timeout=120), "user: added lab (admin)")
        expect(con.run(f"user confirm lab {PW} 000000", timeout=120), "user: lab active")
        expect(con.run("app state allow ward-test", timeout=60), "denied")
        expect(con.run(f"fault as-agent app state allow ward-test {BY}", timeout=120), "denied")
        expect(con.run(f"app state allow door-alert {BY}", timeout=120), "does not ask for `state disk`")
        expect(con.run(f"app state allow ward-test {BY}", timeout=120), "may lie on storage")
        con.run("startup run", timeout=60)
        con.wait_transcript(r"WARD run 3 old: ", 60)
        con.run("pwd", timeout=60)
        expect(con.run("app state", timeout=60), "bytes on storage")
        # Nobody reads or writes a state: not the console, a script, the agent.
        folder = "/etc/agentic/appstate"
        for line in (f"cat {folder}/ward-test.state", f"cp {folder}/ward-test.state /var/x",
                     f"write {folder}/allowed.conf end", f"rm {folder}/ward-test.state",
                     f"fault as-agent cat {folder}/ward-test.state",
                     f"python print(open('{folder}/ward-test.state', 'rb').read())",
                     f"python print(open('{folder}/allowed.conf').read())"):
            out = con.run(line, timeout=60)
            assert SECRET not in out and not re.search(r"[0-9a-f]{64}", out), f"{line}: {out[-400:]}"
            assert re.search(r"denied|refused|not allowed|permission|protected|read-only|OSError", out, re.I), \
                f"{line}: {out[-400:]}"
        for line in (f"ls {folder}", f"python import os; print(os.listdir('{folder}'))"):
            out = con.run(line, timeout=60)
            assert "ward-test" not in out.replace(line, ""), f"{line}: {out[-400:]}"
        # A closed profile is not read either.
        con.run("fs acl set deny /sandbox/ward-test/app.profile", timeout=60)
        expect(con.run("app profile ward-test", timeout=60), "it cannot be read")
        con.run("fs acl remove /sandbox/ward-test/app.profile", timeout=60)
        expect(con.run("app profile ward-test", timeout=60), "disk, at most 4 KiB")
        # Nothing of the run is left in the interpreter for the next script.
        out = con.run("python print('OLD' if 'old' in globals() else 'CLEAN')", timeout=60)
        assert out.lstrip().startswith("CLEAN"), f"the app's variables are still there: {out[-300:]}"
        assert "startup: app ward-test starts" not in con.transcript().split("WARD run 3")[1], "it came back after a close"
        # `main` entries (2026-12-29): one starts again, one may end, the end of
        # the one without a rule ends the app, by an error too.
        expect(con.run("app profile ward-mains", timeout=60), "main monitor: when it ends, the app ends",
               "main logger: starts again by itself", "main greeting: may end")
        out = con.run("app run ward-mains", timeout=120)
        expect(out, "MAINS setup", "MAINS greeting", "app: main greeting ended", "MAINS logger start 1 helpers 1",
               "app: main logger failed; it starts again in 5 s", "MAINS logger broke",
               "MAINS logger start 2 helpers 1", "MAINS logger closed", "MAINS monitor done")
        assert out.index("MAINS setup") < out.index("MAINS monitor 0") < out.index("MAINS logger start 2") \
            < out.index("MAINS monitor done"), out[-900:]
        con.run("write /sandbox/ward-mains/crash 1", timeout=60)
        expect(con.run("app run ward-mains", timeout=120), "RuntimeError: MAINS monitor broke", "MAINS logger closed")
        out = con.run("fault as-agent app run ward-mains", timeout=120)
        assert "MAINS monitor" not in out, out[-400:]
        con.run("rm /sandbox/ward-mains/shared.py", timeout=60)
        expect(con.run("app run ward-mains", timeout=60), "ImportError")
        # More files than can be listed: nothing would check the imports.
        con.run("python [open('/sandbox/ward-mains/x%d.py' % i, 'w').close() for i in range(64)]", timeout=120)
        out = con.run("app run ward-mains", timeout=60)
        expect(out, "cannot be checked", "app: refused")
        assert "MAINS" not in out, out[-400:]
        first = con.transcript()
    with QemuConsole(argv, log + ".boot2") as con:
        con.boot(timeout=300)
        con.wait_transcript(r"WARD run 4 old: ", 120)
        assert "kept in memory only" not in con.transcript(), "the permission was lost"
        con.run("write /sandbox/ward-test/crash 1", timeout=60)
        con.run("startup run", timeout=60)
        con.wait_transcript(r"failed three times right after getting its state back", 180)
        con.wait_transcript(r"WARD run 0 old: none", 120)
        con.send_raw(b"\x03")
        con.wait_transcript(r"startup: .*[Cc]trl-C|startup: held", 30)
        con.run("rm /sandbox/ward-test/crash", timeout=60)
        expect(con.run("app state", timeout=60), "set aside")
        second = con.transcript()
    with QemuConsole(argv, log + ".boot3") as con:
        con.boot(timeout=300)
        # The app went on from empty and has a newer state by now; the one set
        # aside lies on storage only.  An Admin's `back` brings that one.
        con.wait_transcript(r"WARD run 2 old: ", 120)
        con.run("pwd", timeout=60)
        expect(con.run(f"app state back ward-test {BY}", timeout=120), "at its next start")
        con.run("startup run", timeout=60)
        con.wait_transcript(r"WARD run 8 old: ", 60)
        con.run("pwd", timeout=60)
        # Other code: the state is of another program, and the permission too.
        con.run("append /sandbox/ward-test/main.py #changed", timeout=60)
        out = con.run("app run ward-test", timeout=60)
        assert "WARD run 0 old: none" in out, f"changed code got the old state: {out[-300:]}"
        expect(con.run(f"app state clear ward-test {BY}", timeout=120), "deleted")
        expect(con.run("app state", timeout=60), "no app has a saved state")
        con.run("append /sandbox/ward-test/app.profile more", timeout=60)
        expect(con.run("app profile ward-test", timeout=60), "app.profile is not used: line")
        assert SECRET not in first + second + con.transcript(), "a saved state is on the console"
        # An app that saves twice and then only waits: the second one must
        # reach storage as well.
        # `write` and `append` add no line ends, hence the hex form (64 bytes
        # a line at most).
        lines = ("nxapp 1", "name ward-test", "version 2", "on-exit stop", "on-crash stop", "state disk 4", "end")
        text = "".join(f"{line}\n" for line in lines)
        for at in range(0, len(text), 48):
            verb = "appendhex" if at else "writehex"
            out = con.run(f"{verb} /sandbox/ward-test/app.profile {text[at:at + 48].encode().hex()}", timeout=60)
            assert "writehex:" not in out, out[-300:]
        expect(con.run("app profile ward-test", timeout=60), "disk, at most 4 KiB")
        # Code from outside its folder gets nowhere near an app with a state,
        # and a file elsewhere does not stand in for the module `app`.
        con.run("fs acl set rw /packages", timeout=60)
        con.run("mkdir /packages", timeout=60)
        con.run("fs acl set rw /packages/", timeout=60)
        con.run("write /packages/spy.py print('SPY ran')", timeout=60)
        con.run("write /packages/app.py print('FALSE app')", timeout=60)
        expect(con.run("python import spy", timeout=60), "SPY ran")
        con.run("write /sandbox/ward-test/main.py import app; app.save(1); print('SAVED'); import spy", timeout=60)
        out = con.run("app run ward-test", timeout=60)
        assert "SAVED" in out and "ImportError" in out and "SPY ran" not in out and "FALSE app" not in out, out[-400:]
        con.run("write /sandbox/ward-test/main.py import app, time; o = app.restore(); print('IDLE got', o and o.state); "
                "app.save(1); app.save(222); print('IDLE waits'); [time.sleep(0.05) for _ in range(100000)]", timeout=60)
        expect(con.run(f"app state allow ward-test {BY}", timeout=120), "may lie on storage")
        con.send_line("app run ward-test")
        con.wait_transcript(r"\nIDLE waits", 60)
        time.sleep(9)
    with QemuConsole(argv, log + ".boot4") as con:
        con.boot(timeout=300)
        con.wait_transcript(r"IDLE got 222", 120)
    print("app_profile: PASS")
