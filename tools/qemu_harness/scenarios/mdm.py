"""test-mdm: a signed management profile on the device (2026-12-13, version 2
since 2026-12-25).

The disk is staged by the Makefile target (tools/qemu_harness/mdm_stage.py):
an app `ward-app` and profiles signed with throwaway keys, Ed25519 and
ML-DSA-65.  The kernel holds the current and the next management key, a config
key, and the device id `ward3-bed2`.  "Delivery" is a copy into
/var/nxmdm/incoming, which is what `nxdev push` does.

One QEMU process, two boots (the profile's own reboot command):

- nothing delivered: the report says profile-seq 0, compliant yes;
- p1 without a clock is refused (MD11) and applied BY ITSELF once the clock is
  set: startup app set, its command runs the app once and is `done`, the
  report carries the app's digest and names the missing required app;
- refusals, each leaving the applied state alone: tampered body and a file
  signed with the config key (MD10), another device (MD07), an older sequence
  (MD08), an unknown verb in a correctly signed file (MD03), run out (MD11);
  agent origin may not run `mdm apply` or `mdm reboot` nor write, replace or
  remove a file in the delivery folder; a console write to the kernel-only
  state and report files is refused;
- p2: command 1 is NOT run again; somebody is at the console, so command 2
  (restart) is `needs-person` and command 3 waits behind it; `mdm reboot`
  starts the notice and a key stops it; with the quiet times shortened the
  device starts the notice by itself, a key stops that one too, and the next
  one restarts the device;
- after that: command 2 is `done` and not repeated, command 3 runs, the
  startup app the profile chose is announced (a key cancels it);
- p3, signed with the next key: applied while a dialogue is open, but its
  commands wait until it is closed; a missing app, one that raises and one whose code
  is not what the profile names are `failed`; the app's code is `different`; what an Admin sets afterwards is not
  undone.
"""
import datetime
import os
import time

from harness import BANNER, PROMPT, QemuConsole, qemu_virt_argv

INC = "/var/nxmdm/incoming"
RAN = "mdm ran the app"
NOTICE = "mdm: command 2 reboot in 10 s"


def set_clock(con):
    now = datetime.datetime.now(datetime.timezone.utc)
    out = con.run(f"time set {now.strftime('%Y-%m-%dT%H:%M:%SZ')} CONFIRM", timeout=60)
    assert "time: set source=manual" in out, f"clock: {out[-300:]}"


def deliver(con, name):
    con.run(f"rm {INC}/profile.conf.sig", timeout=60)
    con.run(f"rm {INC}/profile.conf", timeout=60)
    con.run(f"cp /var/mdmtest/{name}.conf {INC}/profile.conf", timeout=60)
    con.run(f"cp /var/mdmtest/{name}.conf.sig {INC}/profile.conf.sig", timeout=60)


def refused(con, name, code):
    deliver(con, name)
    out = con.run("mdm apply", timeout=120)
    assert f"mdm: profile refused ({code} " in out, f"{name}: want {code}: {out[-400:]}"
    status = con.run("mdm status", timeout=60)
    assert "profile-seq 5" in status and "last-command 1" in status, \
        f"{name}: a refused profile changed the state: {status[-400:]}"
    assert f"profile-refused {code} " in status and "compliant no" in status, status[-400:]


def nth(con, text, n, timeout):
    """Wait until `text` stands in the transcript for the n-th time."""
    con.wait_transcript("(?s)" + ".*?".join([text.replace("(", r"\(")] * n), timeout)


def run(kernel, log, cpu_args):
    disk = os.environ["NEXUSAI_MDM_TEST_DISK"]
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
        # A clock the device does not believe: unset until `time set`.
        "-rtc", "base=1990-01-01T00:00:00",
    ])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        out = con.run("mdm status", timeout=60)
        assert "device ward3-bed2" in out and "profile-seq 0" in out and "compliant yes" in out, out[-400:]
        assert "MD13" not in out, f"the image does not keep its state: {out[-400:]}"

        # p1: not without a clock, then picked up by itself.
        deliver(con, "p1")
        con.wait_transcript(r"mdm: profile refused \(MD11 clock-not-set\)", 60)
        assert RAN not in con.transcript(), "a command ran without a clock"
        set_clock(con)
        con.wait_transcript(r"mdm: profile seq 5 applied, 1 command\(s\)", 60)
        con.wait_transcript(r"mdm: command 1 run-app ward-app", 30)
        con.wait_transcript(RAN, 60)
        con.run("pwd", timeout=120)
        out = con.run("mdm report", timeout=60)
        for want in ("profile-seq 5", "profile-expires ", "last-command 1", "startup ward-app",
                     "command 1 done run-app ward-app", "app ward-app python ",
                     "missing missing-app", "compliant no", "report written"):
            assert want in out, f"report lacks {want!r}: {out[-600:]}"
        assert "missing ward-app" not in out and "unreadable" not in out, out[-600:]
        out = con.run("cat /var/nxmdm/report.txt", timeout=60)
        assert "nxmdm-report 2" in out and "missing missing-app" in out, out[-400:]
        out = con.run("startup status", timeout=60)
        assert "saved: app ward-app" in out, f"the profile did not set the startup app: {out[-300:]}"
        runs = con.transcript().count(RAN)

        refused(con, "tamper", "MD10")
        refused(con, "other", "MD07")
        refused(con, "old", "MD08")
        refused(con, "wipe", "MD03")
        refused(con, "past", "MD11")
        refused(con, "config", "MD10")
        out = con.run("startup status", timeout=60)
        assert "saved: app ward-app" in out, f"a refused profile changed a setting: {out[-300:]}"

        # The agent may not deliver, withdraw or swap a profile.
        con.run(f"fault as-agent cp /var/mdmtest/p2.conf {INC}/profile.conf", timeout=60)
        con.run(f"fault as-agent rm {INC}/profile.conf.sig", timeout=60)
        out = con.run(f"ls {INC}", timeout=60)
        assert "profile.conf.sig" in out, f"the agent removed a delivered file: {out[-300:]}"
        out = con.run(f"cat {INC}/profile.conf", timeout=60)
        assert "seq 9" in out, f"the agent replaced a delivered profile: {out[-300:]}"
        for verb in ("apply", "reboot", "report"):
            out = con.run(f"fault as-agent mdm {verb}", timeout=60)
            assert "mdm: denied" in out, f"agent origin: mdm {verb}: {out[-300:]}"
        con.run("write /etc/agentic/mdm.state seq 0", timeout=60)
        con.run("write /var/nxmdm/report.txt compliant yes", timeout=60)
        out = con.run("mdm status", timeout=60)
        assert "profile-seq 5" in out, f"a console write reached the state file: {out[-300:]}"
        out = con.run("cat /var/nxmdm/report.txt", timeout=60)
        assert "nxmdm-report 2" in out, f"a console write reached the report: {out[-300:]}"
        out = con.run("mdm reboot", timeout=60)
        assert "no restart is waiting" in out, out[-300:]
        assert con.transcript().count(RAN) == runs, "a refused profile ran a command"

        # p2: command 1 is known; the restart waits for a person.
        deliver(con, "p2")
        con.wait_transcript(r"mdm: profile seq 6 applied, 2 command\(s\)", 60)
        con.wait_transcript(r"mdm: command 2 reboot waits \(recent-input\)", 60)
        out = con.run("mdm status", timeout=60)
        assert "command 1 done" in out and "command 2 needs-person reboot" in out \
            and "command 3 waiting run-app ward-app" in out, out[-500:]
        assert "different" not in out and "compliant yes" in out, f"the app's digest: {out[-500:]}"
        assert NOTICE not in con.transcript(), "the restart did not wait"

        # A person agrees, then a key stops it.
        con.send_line("mdm reboot")
        nth(con, NOTICE, 1, 30)
        con.send_raw(b"x")
        nth(con, "mdm: restart stopped: by a key", 1, 30)
        out = con.run("mdm status", timeout=60)
        assert "command 2 needs-person reboot" in out, out[-500:]

        # Nobody there: the device takes the notice up by itself.  A key stops
        # that one too; the next one is left alone.
        con.run("fault inject mdm-quiet-seconds 5", timeout=60)
        nth(con, NOTICE, 2, 60)
        con.send_raw(b"x")
        nth(con, "mdm: restart stopped: by a key", 2, 30)
        nth(con, NOTICE, 3, 60)
        assert con.transcript().count(RAN) == runs, "a command ran out of order or twice"

        # The device comes back by itself.
        con.expect(BANNER, 300)
        con.expect(PROMPT, 120)
        con.wait_transcript(r"startup: running app ward-app in 5 s", 120)
        # The run itself is test-startup-app's subject; a key cancels it here.
        con.send_raw(b"\r")
        con.wait_transcript(r"startup: cancelled by a key", 30)
        set_clock(con)
        con.wait_transcript(r"mdm: command 3 run-app ward-app", 60)
        con.run("pwd", timeout=120)
        out = con.run("mdm status", timeout=60)
        for want in ("profile-seq 6", "last-command 3", "command 2 done reboot",
                     "command 3 done run-app ward-app", "compliant yes"):
            assert want in out, f"after the restart: lacks {want!r}: {out[-600:]}"
        assert con.transcript().count(RAN) == runs + 1, "command 3 did not run exactly once"
        assert con.transcript().count(NOTICE) == 3, "the restart command ran again"

        # The site's next key.  The applied profile stays in the folder and
        # does not undo what an Admin sets on the device afterwards.
        deliver(con, "p3")
        # A dialogue is open: the profile applies, its commands are not typed
        # into it.
        con.send_line("vitals source wizard")
        con.wait_transcript(r"mdm: profile seq 7 applied, 3 command\(s\)", 90)
        time.sleep(12)  # two more looks
        assert "mdm: command 4" not in con.transcript(), "a command ran into an open dialogue"
        con.send_line("cancel")
        con.wait_transcript(r"mdm: command 6 run-app ward-app not run: its code is not the code", 60)
        con.run("pwd", timeout=120)
        out = con.run("mdm status", timeout=60)
        assert "command 4 failed run-app missing-app" in out \
            and "command 5 failed run-app broken-app" in out \
            and "command 6 failed run-app ward-app" in out, out[-600:]
        assert con.transcript().count(RAN) == runs + 1, "an app ran that is not the code the profile names"
        assert "different ward-app" in out and "compliant no" in out, out[-500:]
        con.run("user add lab admin Correct-Horse-7!", timeout=120)
        con.run("user confirm lab Correct-Horse-7! 000000", timeout=120)
        # Nor does the startup app start by itself with other code.
        out = con.run("startup run", timeout=60)
        assert "is not started: its code is not the one" in out, out[-300:]
        out = con.run("startup off --by lab Correct-Horse-7! 000000", timeout=120)
        assert "startup: off" in out, out[-300:]
        out = con.run("mdm apply", timeout=120)
        assert "refused" not in out, out[-300:]
        out = con.run("startup status", timeout=60)
        assert "at boot: nothing" in out, f"an applied profile overrode the operator: {out[-300:]}"
        assert con.transcript().count("profile seq 7 applied") == 1, "the applied profile was applied again"
    print("mdm: PASS")
